# Windows native chrome runtime verification

This checklist records the real Windows runtime evidence for native chrome
surface recovery, the Windows 10 WARP DX12 descriptor workaround, and
RAM-pressure hibernation in the Windows native chrome blank-out bug report
(issue #102), plus the user-directed Windows uninstaller hardening included in
the same branch. Automated unit tests cover the pure surface skip policy,
bounded retry backoff/deadline scheduling, diagnostics logging, overlay outcome
mapping, Windows wake scheduling helpers, the tab hibernation state machine,
and static NSIS uninstaller guards at source level only; they do not exercise a
Windows host, a real DXGI swapchain, a live CEF UI process, or the Windows
installer/uninstaller. The vendored `vendor/wgpu-hal` patch works around
Windows 10 WARP retaining references to CPU descriptors after `CopyDescriptors`;
row 8 records its owner-executed Windows 10 WARP runtime result, while all other
rows remain source-level/unrun until executed.

- App version under test: Kasumi Browser v0.26.10
- Required environment: Windows 10 host or VMware VM with 2 GB RAM
- Evidence level: **row 8 PASS; rows 1–7 unrun/owner-required** — row 8 was
  executed on Windows 10 with the Microsoft Basic Render Driver (DX12 WARP)
  using the v0.26.10 debug installer on 2026-12-28. Rows 1–7 stay
  unrun/owner-required until an owner executes them on a Windows 10 host/VM and
  records the date, build, `RUST_LOG=debug` excerpt, and result in this
  document. Source-level tests are not Windows runtime verification and no
  verified Windows fix is claimed beyond recorded row 8; the remaining
  surface-recovery and uninstaller work is not verified fixed.

## Setup

1. Build or install the Windows package (or run the sandboxed dev bootstrap)
   for v0.26.10.
2. Capture debug logs from launch: set `RUST_LOG=debug` in the console or
   redirect output to a file, and keep that log during every check.
3. Use a Windows 10 host or a VMware VM with 2 GB RAM (the environment where
   the idle blank-chrome report originated); rows 1–2 include the
   post-blank-chrome recovery check.

## Checklist

| ID | Check | Steps | Expected | Evidence and status |
| --- | --- | --- | --- | --- |
| 1 | ~1-minute blank-chrome reproduction | On Windows 10 (2 GB VM), launch v0.26.10, open a page so the CEF page stays visible, leave the window idle for about 1–2 minutes, and inspect the native rail/HUD without interacting. | Record whether the idle chrome blank/transparent state still reproduces while the CEF page remains visible; note the elapsed time and any skip log lines. | Unrun / owner-required |
| 2 | Post-blank-chrome recovery check | If row 1 blanks the chrome (or trigger a skipped acquire frame), stop touching the mouse/keyboard and wait for the bounded retry or one-second keepalive re-presentation. Then click the rail/HUD controls without moving the pointer first. | Native HUD/rail repaint automatically without unrelated input (within the bounded retry or ~1 s keepalive) and accept clicks; if a skip occurred, recovery is logged (`surface recovered after ...`) and the chrome stays painted. | Unrun / owner-required |
| 3 | `RUST_LOG=debug` skip diagnostics (including `Occluded`) | Inspect the debug log from idle, minimize/restore, and occlusion transitions. Look for `Lost`, `Outdated`, `Timeout`, `Occluded`, and `Validation` surface states. | Every skip state logs state and recovery outcome at debug-or-higher (including `Occluded` at debug, `Validation` at warn); each state logs once per transition (no per-frame log flood), and recovery logs after the next success. | Unrun / owner-required |
| 4 | Bounded retry backoff and no idle busy loop | During a persistent skip (for example minimized/occluded or while triggering a skip), observe log cadence and Task Manager CPU usage while idle. | Retry waits start short (about 50 ms), double up to the 1 s cap, and reset on a successful frame; the Windows `WaitUntil` loop wakes for retries without a full-speed redraw/log loop and without requiring mouse or keyboard input. | Unrun / owner-required |
| 5 | `Lost` recreate / `Outdated` reconfigure recovery | Change display mode or DPI, move between monitors, or sleep/wake where available and inspect the debug log and chrome. | `Lost` recreates the surface with `Instance::create_surface()` then configures it, `Outdated` reconfigures the existing surface, and the chrome repaints after the bounded retry without input. | Unrun / owner-required |
| 6 | 2 GB RAM-pressure hibernation keeps native chrome painted and clickable | Open several tabs to reach high/critical RAM pressure on the 2 GB VM, let the watchdog hibernate background tabs, then inspect and click the rail/HUD/menus. | Background tabs hibernate under the existing high/critical thresholds while the native rail/HUD remains painted, visible, and clickable (no blanking that needs input to recover). | Unrun / owner-required |
| 7 | Windows uninstaller removes the application cleanly (included #102 branch hardening) | Install v0.26.10, try uninstalling while a Kasumi Browser process is running, then close it and run the uninstaller again from Apps & Features (and test quiet `/S`); accept and decline current-user data removal in separate runs. | Running-app uninstall is refused with the close prompt; after closing, program files, shortcuts, and registry entries are removed without the PowerShell quote or working-directory failure; optional current-user data removal works; a real removal failure reports the PowerShell exit code and leaves shortcuts/registry intact for retry. | Unrun / owner-required |
| 8 | Windows 10 WARP DX12 tooltip/sidebar chrome scaling (vendored `wgpu-hal` patch) | On the Windows 10 VM using the Microsoft Basic Render Driver (DX12 WARP), launch v0.26.10 with `RUST_LOG=debug`, load a page with a favicon, hover the rail/HUD to show tooltips, collapse and re-expand the sidebar, and move the mouse away. | The main rail/HUD stays at normal scale with correct fonts and icons, the tooltip overlay renders its own small card normally, and the main chrome never takes on the tooltip's screen size or font atlas after tooltip/overlay creation or favicon upload. | **PASS** (owner-confirmed 2026-12-28): v0.26.10 debug installer on Windows 10 `Microsoft Basic Render Driver` (DX12 WARP); `RUST_LOG=debug` log recorded 15 tooltip overlay shows, 10 rail expansion toggles and a 16x16 favicon upload while every post-tooltip main-chrome frame kept `screen_in_points=1440x702.5`, `view=(1440.0x702.5)`, bounds `(-0.2,-0.2)..(1440.2,702.8)`, with zero `suspicious tessellated`/`Oversized` warnings and clean exit; owner confirmed the issue is fixed. |

## Recorded results

- **Row 8 — PASS (2026-12-28, owner-executed Windows 10 WARP run):** v0.26.10
  debug installer (`target/kasumi-browser-0.26.10-debug-setup.exe`, rebuilt
  2026-12-28 00:31) ran on Windows 10 with adapter `Microsoft Basic Render
  Driver` (Dx12). The captured `RUST_LOG=debug` log (`target/kasumi-debug.log`,
  07:47–07:51 UTC) recorded 15 tooltip overlay shows, 10 rail expansion toggles
  and a `Managed(1)` 16x16 favicon upload. Every main chrome frame
  around/after those events reported `surface texture=2880x1405`,
  `screen_in_points=1440x702.5`, `view=(1440.0x702.5)` and tessellated bounds
  within the full window; there were no `suspicious tessellated` or
  `Oversized` warnings and the process exited cleanly. Owner confirmed the
  giant/blank chrome issue is fixed.
- **Rows 1–7:** unrun/owner-required as of 2026-12-28; no Windows runtime
  evidence recorded yet for those rows.

## Source-level automated coverage (not Windows runtime evidence)

The repository includes source-level automated tests for the pure
`SurfaceSkipStatus`/`SurfaceSkipPolicy` mapping (`Lost` recreate+retry,
`Outdated` reconfigure+retry, `Timeout` retry, `Occluded` wait, `Validation`
warn), bounded exponential retry backoff and due-deadline behaviour, overlay
retry outcome mapping, a captured-subscriber diagnostics test asserting
debug-or-higher logs for every skip state (including `Occluded`) with
transition suppression and recovery, `next_loop_deadline`/redraw scheduling
helpers including the one-second Windows idle keepalive presentation, critical
RAM-pressure hibernation reporting a visible change, and static NSIS
uninstaller checks (plugin-temp PowerShell script with retry, `$PLUGINSDIR`
working directory, and exit-code reporting). The Windows debug cross-build
compiles the vendored `vendor/wgpu-hal` DX12 patch with zero warnings; the row 8
runtime result above comes from the owner-executed Windows 10 WARP run, not from
these tests. The checks run on the development host without Windows, a real
wgpu swapchain, CEF, or the Windows installer/uninstaller; passing them is
source-level evidence only and does not satisfy any unrun Windows runtime row.
