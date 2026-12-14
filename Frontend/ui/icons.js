(() => {
    const A = (...d) => d.map(x => `<path d="${x}"/>`).join('');
    const P = {
        gear: '<circle cx="12" cy="12" r="3.5"/>' + A('M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M18.7 5.3l-2.1 2.1M7.4 16.6l-2.1 2.1'),
        user: '<circle cx="12" cy="8" r="4"/>' + A('M4 21c0-4.4 3.6-7 8-7s8 2.6 8 7'),
        folder: A('M3 6.5A1.5 1.5 0 014.5 5h4.2l2 2.5h8.8A1.5 1.5 0 0121 9v9.5a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18.5z'),
        globe: '<circle cx="12" cy="12" r="9"/>' + A('M3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18'),
        shield: A('M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z'),
        bell: A('M6 16v-5a6 6 0 0112 0v5l2 2H4zM10 21h4'),
        home: A('M3 11l9-8 9 8M5 10v10h14V10'),
        refresh: A('M20 11a8 8 0 10-2.3 6.3M20 4v7h-7'),
        pause: A('M8 5v14M16 5v14'), play: A('M7 4l13 8-13 8z'), plus: A('M12 5v14M5 12h14'),
        trash: A('M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13'),
        open: A('M14 4h6v6M20 4l-9 9M18 14v6H4V6h6'),
        clock: '<circle cx="12" cy="12" r="9"/>' + A('M12 7v5l3 2'),
        save: A('M5 4h11l3 3v13H5zM8 4v5h7M8 20v-6h8v6'),
        signin: A('M15 4h5v16h-5M10 8l4 4-4 4M14 12H3'), signout: A('M9 4H4v16h5M16 8l4 4-4 4M20 12H9'),
        key: '<circle cx="8" cy="15" r="4"/>' + A('M11 12l9-9M16 7l3 3'),
        min: A('M5 12h14'), max: '<rect x="5" y="5" width="14" height="14" rx="1"/>',
        winres: A('M8 8V5h11v11h-3M5 8h11v11H5z'), close: A('M6 6l12 12M18 6L6 18'),
        transfer: A('M8 20V5M4 9l4-4 4 4M16 4v15M12 15l4 4 4-4'),
        file: A('M6 3h8l5 5v13H6zM14 3v5h5'), check: A('M5 12l5 5 9-12'),
        snap: '<circle cx="12" cy="13.5" r="3"/>' + A('M4 8h4l2-3h4l2 3h4v11H4z'),
        cloud: A('M7 18a4 4 0 01-.5-8 5.5 5.5 0 0110.7 1A3.5 3.5 0 0117 18z'),
        warning: A('M12 4l9 16H3zM12 10v4M12 17.2v.1'),
        download: A('M12 4v11M7 11l5 5 5-5M5 20h14'), undo: A('M4 9h10a5 5 0 010 10H8M4 9l4-4M4 9l4 4'), menu: A('M4 7h16M4 12h16M4 17h16'),
        more: '<circle cx="5" cy="12" r="1.5" fill="currentColor" stroke="none"/><circle cx="12" cy="12" r="1.5" fill="currentColor" stroke="none"/><circle cx="19" cy="12" r="1.5" fill="currentColor" stroke="none"/>',
        back: A('M15 5l-7 7 7 7'),
        search: '<circle cx="10.5" cy="10.5" r="6.5"/>' + A('M15.5 15.5L21 21')
    };
    const CP = {
        '\ue753': 'cloud', '\ue921': 'min', '\ue922': 'max', '\ue923': 'winres', '\ue8bb': 'close', '\ue80f': 'home', '\ue8b7': 'folder', '\ue713': 'gear', '\ue77b': 'user', '\ue72c': 'refresh', '\ue769': 'pause', '\ue768': 'play', '\ue710': 'plus', '\ue895': 'refresh', '\uea6a': 'transfer', '\ue81c': 'clock', '\ue72b': 'back', '\ue721': 'search', '\ue74e': 'download', '\ue785': 'signin', '\uf3b1': 'signout', '\ue8d7': 'key', '\ue838': 'open', '\ue74d': 'trash', '\ue898': 'snap', '\ue777': 'undo', '\ue7ba': 'warning',
        '⚙': 'gear', '👤': 'user', '🗀': 'folder', '🌐': 'globe', '🗎': 'file', '☰': 'menu', '⇅': 'transfer', '＋': 'plus', '✓': 'check'
    };
    window.ic = n => `<svg viewBox="0 0 24 24" width="1em" height="1em" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" style="display:block">${P[n] || ''}</svg>`;
    const sel = '.glyph,.brand-glyph,.ico', conv = g => { const n = CP[g.textContent.trim()]; if (n) g.innerHTML = ic(n) };
    const fix = r => { if (r.matches?.(sel)) conv(r); r.querySelectorAll?.(sel).forEach(conv) };
    const go = () => { fix(document.documentElement); new MutationObserver(m => m.forEach(x => { fix(x.target.nodeType === 1 ? x.target : x.target.parentElement || document.documentElement); x.addedNodes.forEach(a => a.nodeType === 1 && fix(a)) })).observe(document.documentElement, { childList: true, subtree: true, characterData: true }) };
    document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', go) : go();
})();
