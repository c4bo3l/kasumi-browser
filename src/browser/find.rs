//! Rich in-page find bridge.
//!
//! CEF's `FindHandler` is intentionally used for the fast substring path. It
//! does not expose snippets, headings, regular expressions, or multiple match
//! colours, so Kasumi installs a small, idempotent renderer shim after each
//! main-frame load. The shim walks text nodes with a `TreeWalker`, records
//! `Range` objects, paints them through `CSS.highlights` without mutating the
//! DOM, and sends bounded JSON snippets back over the internal console channel
//! already used by the other native UI shims.

use crate::events::FindSnippet;
use serde::Deserialize;
use serde_json::json;

/// Console marker used for rich find results.
pub const FIND_RESULT_CONSOLE_PREFIX: &str = "__KASUMI_FIND_RESULT__:";
/// Upper bound for a console control payload before serde is allowed to build
/// strings from it. The shim itself emits at most 80 snippets.
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
/// Largest integer JavaScript can represent exactly (`Number.MAX_SAFE_INTEGER`,
/// 2^53 - 1). Bridge tokens embedded as JS number literals must fit in this
/// range or JS rounds them and the round-trip comparison fails.
pub const JS_MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// JSON payload emitted by the renderer shim.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindResultPayload {
    #[serde(default)]
    pub request_id: u64,
    #[serde(default)]
    pub auth: u64,
    #[serde(default)]
    pub bridge_token: u64,
    #[serde(default)]
    pub count: i32,
    #[serde(default)]
    pub active_ordinal: i32,
    #[serde(default)]
    pub snippets: Vec<FindSnippet>,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub cleared: bool,
}

/// Parse an internal console message emitted by the find shim.
///
/// Parsing stays permissive about the numeric fields: callers compare
/// `bridge_token`/`auth` against the currently expected JS-safe tokens.
pub fn parse_result(message: &str) -> Option<FindResultPayload> {
    let payload = message.strip_prefix(FIND_RESULT_CONSOLE_PREFIX)?.trim();
    if payload.is_empty() || payload.len() > MAX_PAYLOAD_BYTES || !payload.starts_with('{') {
        return None;
    }
    serde_json::from_str(payload).ok()
}

/// Whether `token` is a nonzero integer that round-trips exactly through a
/// JavaScript number.
pub fn safe_bridge_token(token: u64) -> bool {
    token != 0 && token <= JS_MAX_SAFE_INTEGER
}

static NEXT_BRIDGE_TOKEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0x9E37_79B9_7F4A_7C15);

/// Allocate an unguessable per-load token used to tag shim installations and
/// per-request rich results. The token is always nonzero and fits in
/// `JS_MAX_SAFE_INTEGER` so it survives the Rust -> JS -> JSON round-trip.
pub fn fresh_bridge_token() -> u64 {
    let counter =
        NEXT_BRIDGE_TOKEN.fetch_add(0x9E37_79B9_7F4A_7C15, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = counter ^ nanos.rotate_left(17) ^ ((std::process::id() as u64) << 32);
    // Fold the upper bits into the 53-bit JS-safe range and mix once more so
    // every source (counter, clock, pid) contributes to the retained bits.
    let folded = (mixed >> 53) ^ mixed;
    let mixed = folded.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let token = ((mixed >> 53) ^ mixed) & JS_MAX_SAFE_INTEGER;
    token | 1
}

/// Renderer shim for one tab/load owner token and per-load bridge token.
pub fn shim_script(owner: u64, bridge_token: u64) -> String {
    RENDERER_SHIM
        .replace("__KASUMI_FIND_OWNER__", &owner.to_string())
        .replace("__KASUMI_FIND_BRIDGE_TOKEN__", &bridge_token.to_string())
}

/// Build the script that runs a new find request. The shim is re-installed on
/// every request so a tab restored or navigated before `on_load_end` still
/// supports find immediately.
pub fn run_script(
    owner: u64,
    bridge_token: u64,
    request_id: u64,
    auth: u64,
    query: &str,
    match_case: bool,
    regex: bool,
    whole_word: bool,
    multi_term: bool,
) -> String {
    let options = json!({
        "requestId": request_id,
        "query": query,
        "matchCase": match_case,
        "regex": regex,
        "wholeWord": whole_word,
        "multiTerm": multi_term,
    });
    let shim = shim_script(owner, bridge_token);
    format!(
        "{shim}\n(function(){{const f=window.__kasumiFind;if(!f||f.__kasumiOwner!=={owner}||f.__kasumiBridgeToken!=={bridge_token})return;f.run({options},{auth});}})();"
    )
}

/// Build the script that removes all highlights and ranges.
pub fn clear_script(owner: u64, bridge_token: u64) -> String {
    let shim = shim_script(owner, bridge_token);
    format!(
        "{shim}\n(function(){{const f=window.__kasumiFind;if(f&&f.__kasumiOwner==={owner}&&f.__kasumiBridgeToken==={bridge_token})f.clear();}})();"
    )
}

/// Build the script that focuses the one-based match ordinal.
pub fn focus_script(owner: u64, bridge_token: u64, ordinal: i32) -> String {
    let zero_based = ordinal.saturating_sub(1).max(0);
    format!(
        "(function(){{const f=window.__kasumiFind;if(f&&f.__kasumiOwner==={owner}&&f.__kasumiBridgeToken==={bridge_token})f.focus({zero_based});}})();"
    )
}

/// Build the script that advances the active rich match.
pub fn next_script(owner: u64, bridge_token: u64, forward: bool) -> String {
    let forward = if forward { "true" } else { "false" };
    format!(
        "(function(){{const f=window.__kasumiFind;if(f&&f.__kasumiOwner==={owner}&&f.__kasumiBridgeToken==={bridge_token})f.next({forward});}})();"
    )
}

/// Renderer shim installed by the browser process after main-frame loads and
/// again before every find request. It never mutates the page DOM.
pub const RENDERER_SHIM: &str = r##"
(() => {
  const OWNER = __KASUMI_FIND_OWNER__;
  const BRIDGE_TOKEN = __KASUMI_FIND_BRIDGE_TOKEN__;
  const existing = window.__kasumiFind;
  if (existing && existing.__kasumiOwner === OWNER && existing.__kasumiBridgeToken === BRIDGE_TOKEN) return;
  // A page-seeded object is never replaced; only a previous Kasumi shim may
  // be reinstalled with a new per-load bridge token.
  if (existing && existing.__kasumiShim !== true) return;

  const PREFIX = '__KASUMI_FIND_RESULT__:';
  const HIGHLIGHT_PREFIX = 'kasumi-find-';
  const ACTIVE_HIGHLIGHT = 'kasumi-find-active';
  const CONTEXT_CHARS = 60;
  const MAX_SNIPPETS = 80;
  const MAX_MATCHES = 500;
  const supportsHighlights = !!(window.CSS && CSS.highlights && window.Highlight);

  const state = {
    requestId: 0,
    auth: 0,
    ranges: [],
    matches: [],
    active: -1,
    highlightNames: [],
  };

  const post = (payload) => {
    try {
      payload.auth = state.auth;
      payload.bridgeToken = BRIDGE_TOKEN;
      console.log(PREFIX + JSON.stringify(payload));
    } catch (_) {}
  };
  const escapeRegExp = (value) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const compact = (value) => String(value || '').replace(/\s+/g, ' ').trim();
  const truncate = (value, limit) => {
    const text = compact(value);
    return text.length > limit ? text.slice(0, limit - 1) + '…' : text;
  };

  // Internal resets from run() must not emit a cleared control message: that
  // would race the fresh result payload and make the browser drop the query.
  const clear = (notify = true) => {
    state.ranges = [];
    state.matches = [];
    state.active = -1;
    if (supportsHighlights) {
      for (const name of state.highlightNames) CSS.highlights.delete(name);
      CSS.highlights.delete(ACTIVE_HIGHLIGHT);
    }
    state.highlightNames = [];
    if (notify) {
      post({ requestId: state.requestId, count: 0, activeOrdinal: -1, snippets: [], cleared: true });
    }
  };

  const buildPatterns = (options) => {
    const query = String(options.query || '');
    const flags = options.matchCase ? 'g' : 'gi';
    if (options.regex) return [{ source: query, flags, index: 0 }];
    const pieces = options.multiTerm
      ? query.split(/\s*[|;]\s*/).filter((term) => term.length > 0)
      : [query];
    return pieces.map((term, index) => {
      const source = options.wholeWord ? '\\b(?:' + escapeRegExp(term) + ')\\b' : escapeRegExp(term);
      return { source, flags, index };
    });
  };

  const headingBreadcrumb = (node, parent) => {
    const inside = parent && parent.closest('h1,h2,h3');
    if (inside) return truncate(inside.textContent, 120);
    const headings = Array.from(document.querySelectorAll('h1,h2,h3'));
    const preceding = headings.filter((heading) =>
      !!(node.compareDocumentPosition(heading) & Node.DOCUMENT_POSITION_PRECEDING));
    const last = (level) => preceding.filter((heading) =>
      heading.tagName.toLowerCase() === level).pop();
    return [last('h1'), last('h2'), last('h3')]
      .map((heading) => heading && truncate(heading.textContent, 80))
      .filter(Boolean)
      .join(' › ');
  };

  const contextSentence = (text, start, end) => {
    const left = Math.max(text.lastIndexOf('.', Math.max(0, start - 1)),
      text.lastIndexOf('!', Math.max(0, start - 1)),
      text.lastIndexOf('?', Math.max(0, start - 1))) + 1;
    const rightCandidates = ['.', '!', '?'].map((mark) => text.indexOf(mark, end));
    const right = rightCandidates.filter((index) => index >= 0);
    const stop = right.length ? Math.min.apply(null, right) + 1 : text.length;
    return compact(text.slice(left, stop));
  };

  const makeSnippet = (match, ordinal) => {
    const node = match.range.startContainer;
    const parent = node.parentElement;
    const text = String(node.nodeValue || '');
    const start = match.range.startOffset;
    const end = match.range.endOffset;
    const line = compact(text);
    const anchor = parent && parent.closest('a');
    return {
      ordinal: ordinal,
      before: compact(text.slice(Math.max(0, start - CONTEXT_CHARS), start)),
      matched: compact(text.slice(start, end)),
      after: compact(text.slice(end, end + CONTEXT_CHARS)),
      heading: headingBreadcrumb(node, parent),
      href: anchor ? String(anchor.href || '') : '',
      line: truncate(line, 360),
      sentence: truncate(contextSentence(text, start, end), 360),
      termIndex: match.termIndex,
    };
  };

  const applyHighlights = () => {
    if (!supportsHighlights || state.matches.length === 0) return;
    const byTerm = new Map();
    for (const match of state.matches) {
      if (!byTerm.has(match.termIndex)) byTerm.set(match.termIndex, []);
      byTerm.get(match.termIndex).push(match.range);
    }
    for (const [termIndex, ranges] of byTerm.entries()) {
      const name = HIGHLIGHT_PREFIX + termIndex;
      try {
        CSS.highlights.set(name, new Highlight(...ranges));
        state.highlightNames.push(name);
      } catch (_) {}
    }
  };

  const focus = (index) => {
    if (!state.matches.length) return;
    const next = Math.max(0, Math.min(state.matches.length - 1, index));
    state.active = next;
    const match = state.matches[next];
    if (supportsHighlights) {
      CSS.highlights.delete(ACTIVE_HIGHLIGHT);
      try {
        CSS.highlights.set(ACTIVE_HIGHLIGHT, new Highlight(match.range));
      } catch (_) {}
    }
    try {
      const element = match.range.startContainer.parentElement;
      if (element && element.scrollIntoView) {
        element.scrollIntoView({ block: 'center', inline: 'nearest' });
      }
      const selection = window.getSelection();
      if (selection) {
        selection.removeAllRanges();
        selection.addRange(match.range);
      }
    } catch (_) {}
    post({
      requestId: state.requestId,
      count: state.matches.length,
      activeOrdinal: next + 1,
      snippets: [],
      cleared: false,
    });
  };

  const run = (options, auth) => {
    state.auth = Number(auth || 0);
    state.requestId = Number(options.requestId || 0);
    clear(false);
    state.requestId = Number(options.requestId || 0);
    const query = String(options.query || '');
    if (!query.trim()) return;

    let patterns;
    try {
      patterns = buildPatterns(options);
    } catch (error) {
      post({
        requestId: state.requestId,
        count: 0,
        activeOrdinal: -1,
        snippets: [],
        error: String(error && error.message ? error.message : error),
        cleared: false,
      });
      return;
    }

    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        const parent = node.parentElement;
        if (!parent || !node.nodeValue || !node.nodeValue.trim()) return NodeFilter.FILTER_REJECT;
        if (parent.closest('script,style,noscript,template')) return NodeFilter.FILTER_REJECT;
        return NodeFilter.FILTER_ACCEPT;
      },
    });

    let node = walker.nextNode();
    while (node && state.matches.length < MAX_MATCHES) {
      const text = String(node.nodeValue || '');
      for (const pattern of patterns) {
        if (!pattern.source) continue;
        let regex;
        try {
          regex = new RegExp(pattern.source, pattern.flags);
        } catch (error) {
          post({
            requestId: state.requestId,
            count: state.matches.length,
            activeOrdinal: -1,
            snippets: [],
            error: String(error && error.message ? error.message : error),
            cleared: false,
          });
          return;
        }
        let found;
        while ((found = regex.exec(text)) !== null) {
          const matched = found[0];
          if (!matched.length) {
            regex.lastIndex += 1;
            continue;
          }
          const range = document.createRange();
          range.setStart(node, found.index);
          range.setEnd(node, found.index + matched.length);
          state.ranges.push(range);
          state.matches.push({ range: range, termIndex: pattern.index });
          if (state.matches.length >= MAX_MATCHES) break;
        }
        if (state.matches.length >= MAX_MATCHES) break;
      }
      node = walker.nextNode();
    }

    applyHighlights();
    post({
      requestId: state.requestId,
      count: state.matches.length,
      activeOrdinal: state.matches.length ? 1 : -1,
      snippets: state.matches.slice(0, MAX_SNIPPETS).map(makeSnippet),
      error: '',
      cleared: false,
    });
    if (state.matches.length) focus(0);
  };

  const next = (forward) => {
    if (!state.matches.length) return;
    const base = state.active < 0 ? (forward ? -1 : 0) : state.active;
    const length = state.matches.length;
    focus((base + (forward ? 1 : -1) + length) % length);
  };

  const api = Object.freeze({
    __kasumiShim: true,
    __kasumiOwner: OWNER,
    __kasumiBridgeToken: BRIDGE_TOKEN,
    run: run,
    clear: clear,
    focus: focus,
    next: next
  });
  try {
    Object.defineProperty(window, '__kasumiFind', {
      value: api,
      writable: false,
      configurable: true,
      enumerable: false
    });
  } catch (_) {}
})();
"##;

#[cfg(test)]
#[path = "find/tests.rs"]
mod tests;
