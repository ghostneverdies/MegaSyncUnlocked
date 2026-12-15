// Makes the WebView behave like a native app window: no reload, no dev tools, no browser
// shortcuts, no context menu, no zoom, no drag-and-drop navigation, no accidental history jumps.
(() => {
  const block = e => { e.preventDefault(); e.stopPropagation(); };
  document.addEventListener('contextmenu', block, true);

  const FKEYS = new Set(['F3', 'F5', 'F6', 'F7', 'F11', 'F12']);
  const CTRL_BLOCK = new Set(['r', 'p', 'u', 's', 'o', 'n', 'g', 'h', 'j', 'l', 'd', 'e', 'f', 'k', 'w', 't', '+', '-', '=', '_', '0', 'pageup', 'pagedown']);
  document.addEventListener('keydown', e => {
    const k = String(e.key || '').toLowerCase();
    const ctrl = e.ctrlKey || e.metaKey;
    if (FKEYS.has(e.key)) return block(e);
    if (e.altKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'Home')) return block(e);
    if (ctrl && e.shiftKey && ['i', 'j', 'c', 'r', 'delete', 'n', 'p', 's'].includes(k)) return block(e);
    if (ctrl && CTRL_BLOCK.has(k)) return block(e);
    if (k === 'browserback' || k === 'browserforward' || k === 'browserrefresh' || k === 'browsersearch') return block(e);
  }, true);

  // Ctrl + wheel / pinch zoom
  document.addEventListener('wheel', e => { if (e.ctrlKey) e.preventDefault(); }, { passive: false, capture: true });
  ['gesturestart', 'gesturechange', 'gestureend'].forEach(t => document.addEventListener(t, block, true));

  // Dropping a file onto the window must not navigate to it.
  ['dragover', 'drop', 'dragstart'].forEach(t => document.addEventListener(t, e => {
    if (t === 'dragstart' && e.target && e.target.closest && e.target.closest('input,textarea')) return;
    e.preventDefault();
  }, true));

  // Side mouse buttons never trigger browser history; the app handles them itself (see app.js).
  ['mousedown', 'mouseup', 'auxclick', 'pointerdown', 'pointerup'].forEach(t =>
    document.addEventListener(t, e => { if (e.button === 3 || e.button === 4) e.preventDefault(); }, true));
})();
