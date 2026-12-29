# Download quarantine runtime check

Applies to **Kasumi Browser v0.27.0** (epic #33, story #58).

Checklist: `docs/verification/download-quarantine-runtime-check.md`.

This checklist records the verification boundary for the download quarantine
and asynchronous scan feature. Automated helper/worker tests are **source-level
evidence only**; every platform runtime row below remains **Unrun /
owner-required** because no human-executed app download smoke was performed in
the unattended build environment. Do not record a row as PASS without a person
running it on the named platform and recording the observed result.

## Behavior summary

- Completed transfers are staged under `<data_dir>/quarantine` (owner-only,
  symlink-rejecting) while the download row shows **Scanning**; the intended
  final destination stays absent until a clean/allow verdict.
- The dedicated `kasumi-download-scan` worker thread runs each backend scan with
  a configured deadline; slow scans time out with the configured timeout verdict
  while later jobs continue on the coordinator.
- Clean/allow verdicts apply the platform hook and atomically move the
  quarantined file to its final destination (Completed + completion toast).
- Infected, timeout-blocked, oversized-blocked, backend-failure, worker-spawn
  failure, and platform-hook-failure outcomes keep the file quarantined and mark
  the row **Blocked** with a blocked toast; the final destination is never
  created. Finalize-move races demote to **Interrupted** + failed toast.
- Platform hooks: macOS `com.apple.quarantine` xattr via `/usr/bin/xattr -w`;
  Windows Mark-of-the-Web (`Zone.Identifier` ADS) or Defender
  `MpCmdRun.exe -Scan -ScanType 3 -File <path>`; Linux optional local `clamd`
  `zINSTREAM` over a configured TCP/Unix endpoint (unconfigured/unreachable/
  malformed responses fail closed to Blocked).
- Private/Banking downloads keep their memory-only SQLite privacy; Banking
  cleanup cancels pending scans and removes quarantined Banking files. Shutdown
  never finalizes scanning files and startup normalizes stale `scanning` rows to
  `blocked`.
- `source-at-final` edge (Save-As): CEF's native Save-As dialog chooses an
  absolute final path and non-segmentable CEF transfers write there during the
  transfer (the OS dialog is outside Kasumi's quarantine redirection). At the
  Completed event the row stays InProgress while the scan worker moves the file
  into quarantine and confirms it with `DownloadScanQuarantined`, only then
  entering Scanning for the verdict; on Blocked the final path is removed and
  the bytes remain quarantined. If the move fails or is canceled, leftover
  final/quarantine paths are removed fail-closed. Segmentable Save-As HTTP
  transfers are taken over by the native writer, which writes and finalizes
  inside quarantine from the start.

## Automated evidence inventory (source-level only)

These automated tests run on every host and are not runtime verification:

- `cargo test --lib --offline browser::download_scan` — policy defaults,
  quarantine root/path/owner-only creation (including symlink rejection),
  clean hook+move, infected block, backend/hook failure block, timeout verdicts
  for Block and Allow, detached timed-out backend with later job progress,
  large-file verdicts for Block and Allow without backend scan, metadata error,
  Save-As `source_at_final` quarantine-before-scan, finalize-race
  `FinalizeFailed`/replace semantics, unavailable-worker failure, local TCP
  `clamd` INSTREAM fixture (OK/FOUND/malformed/unconfigured/unreachable),
  macOS payload/xattr argument helpers plus a macOS temp-file write/read-back
  check of `com.apple.quarantine`, source-at-final cancellation cleanup and
  shutdown non-finalization, Windows MOTW content/ADS/Defender exit-code
  helpers, and Defender command-exit mapping.
- `cargo test --lib --offline browser::hibernation` — TabManager integration
  tests prove the final path is absent while Scanning, UI tick/pump stays
  responsive during a gated slow scan, clean verdict moves to final + Completed
  notification, infected/timeout/large-file/backend-failure verdicts leave
  final absent + Blocked notification + quarantined bytes, CEF Completed
  interception into Scanning, CEF Save-As source-at-final quarantine move,
  captured Save-As mode across preference toggles, shutdown keeps scanning files
  quarantined and normalizes rows, worker spawn failure blocks, an unusable
  quarantine directory blocks both CEF-completed and native starts without
  creating the final path, and stale scanning seed rows become Blocked.
- `cargo test --lib --offline browser::parallel_download` — cross-volume
  finalize preserves no-overwrite/replace semantics and re-applies the platform
  hook before publish; temp-file cleanup on source-open failure.
- `cargo test --lib --offline events::tests` — `Scanning`/`Blocked` storage-key
  round trips, `is_finished` includes Blocked only, `DownloadScanCompleted`
  owned outcome Debug/round-trip.
- `cargo test --lib --offline storage::db::tests` — stale `scanning` rows load
  as `blocked` with zero speed and clear-finished includes `blocked`.
- `cargo test --lib --offline ui::chrome::tests` — "Scanning"/"Blocked" labels,
  summary active/failed counts, rail badge in-flight Scanning, no progress bar
  for Scanning/Blocked, no open/reveal for Blocked (Retry only), blocked error
  toast text, and bubble render coverage.
- `cargo test --all-targets --offline` — full Rust suite status (see
  `RELEASE_NOTES.md` for the recorded counts at v0.27.0).

## Manual platform smoke checklist

Every row below is **Unrun / owner-required**. Record the date, platform, app
version, observed final-destination state, quarantine path state, and UI state
after a person actually executes the row. Do not infer runtime results from the
automated tests.

| Row | Platform | Step | Expected observation | Result |
| --- | --- | --- | --- | --- |
| 1 | All | Start a small clean auto-save download and watch it finish. | Row shows **Scanning** while the final destination stays absent; bytes exist only under `<data_dir>/quarantine`; clean verdict then moves the file to its final destination and shows **Completed** with a completion toast. | Unrun / owner-required |
| 2 | All | Serve an infected/blocking fixture (for example an EICAR test string with a policy/backend that reports infected) and download it. | Final destination is never created; row becomes **Blocked** with blocked toast; the file remains isolated in quarantine. | Unrun / owner-required |
| 3 | All | Download a fixture larger than `max_scan_bytes` with large-file verdict Block, then with Allow. | Block keeps final absent + row **Blocked**; Allow applies the platform hook and completes with final destination present. | Unrun / owner-required |
| 4 | All | Force a scan timeout fixture with timeout verdict Block, then Allow. | Block shows **Blocked** and keeps final absent while the UI stays responsive; Allow completes to the final destination after the timeout verdict. | Unrun / owner-required |
| 5 | All | Observe the downloads bubble/badge while a transfer is Scanning and after it becomes Blocked. | Scanning row label is **Scanning** and counts as active/in-flight in the summary and rail badge; Blocked row has no Open file/Show in folder controls and counts as failed. | Unrun / owner-required |
| 6 | All | Quit the app while a download is Scanning, then relaunch. | Shutdown leaves the quarantined file out of the final destination; restart shows the row as **Blocked**, never Completed. | Unrun / owner-required |
| 7 | macOS | Complete a clean download and inspect `xattr -p com.apple.quarantine <final file>`. | Final file carries `com.apple.quarantine` with a valid `flags;hex-timestamp;agent;UUID` payload; a forced xattr failure blocks the file instead. | Unrun / owner-required |
| 8 | Windows | Complete a clean download under MOTW mode and inspect `Get-Content -Stream Zone.Identifier <final file>`. | Final file carries `[ZoneTransfer]` / `ZoneId=3`; a forced write failure blocks the file instead. | Unrun / owner-required |
| 9 | Windows | Complete downloads under Defender mode for clean, infected, and command-failure cases. | `MpCmdRun.exe` exit 0 completes, exit 2 blocks as infected, other exits/failures keep the file quarantined and Blocked. | Unrun / owner-required |
| 10 | Linux | With the Linux launch gate still fail-closed, run the local `clamd` backend fixture/helper only; defer full app smoke until Linux support is available. | Configured local `clamd` endpoint streams `zINSTREAM` and maps `OK`/`FOUND`/errors; unconfigured/unreachable responses block. Full Linux app smoke remains blocked behind the unavailable Linux support gate. | Unrun / owner-required |

## Evidence record

- **Current result:** all manual rows 1–10 are **Unrun / owner-required**.
- No PASS claim is recorded for macOS xattr, Windows MOTW/Defender, or Linux
  `clamd` app runtime behavior in v0.27.0; only the automated source-level
  tests listed above ran in the unattended environment.
- Runtime smoke must be re-recorded after any change to quarantine paths,
  scan policy defaults, platform hook commands, or shutdown handling.
