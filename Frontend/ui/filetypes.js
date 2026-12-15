// File-type icons: a coloured page with a category glyph and the extension as a label.
(() => {
  const C = {
    pdf: '#e5393d', word: '#2b6fd6', excel: '#1f9d55', ppt: '#e2692c', image: '#8e5bd9', video: '#d94f8c',
    audio: '#14a3b8', archive: '#d9a21b', code: '#4f8cff', web: '#e8743b', data: '#5c8fb8', text: '#7b8794',
    exe: '#5b6472', lib: '#6e7a8a', disk: '#8a6d4b', font: '#b05cc4', design: '#e0457b', book: '#2e9e8f',
    config: '#7b8794', log: '#6b7280', cert: '#3aa675', torrent: '#4aa34a', model: '#c27a2c', def: '#7b8794'
  };
  const MAP = {
    pdf: 'pdf', doc: 'word', docx: 'word', dot: 'word', dotx: 'word', odt: 'word', rtf: 'word', pages: 'word',
    xls: 'excel', xlsx: 'excel', xlsm: 'excel', xlsb: 'excel', ods: 'excel', numbers: 'excel', csv: 'excel', tsv: 'excel',
    ppt: 'ppt', pptx: 'ppt', pps: 'ppt', ppsx: 'ppt', odp: 'ppt', key: 'ppt',
    jpg: 'image', jpeg: 'image', png: 'image', gif: 'image', bmp: 'image', webp: 'image', tif: 'image', tiff: 'image',
    heic: 'image', heif: 'image', ico: 'image', raw: 'image', cr2: 'image', nef: 'image', avif: 'image', jfif: 'image',
    mp4: 'video', mkv: 'video', avi: 'video', mov: 'video', wmv: 'video', flv: 'video', webm: 'video', m4v: 'video',
    mpg: 'video', mpeg: 'video', '3gp': 'video', ts: 'code',
    mp3: 'audio', wav: 'audio', flac: 'audio', aac: 'audio', ogg: 'audio', m4a: 'audio', wma: 'audio', opus: 'audio', mid: 'audio', midi: 'audio',
    zip: 'archive', rar: 'archive', '7z': 'archive', tar: 'archive', gz: 'archive', bz2: 'archive', xz: 'archive', tgz: 'archive', cab: 'archive', zst: 'archive',
    js: 'code', mjs: 'code', cjs: 'code', jsx: 'code', tsx: 'code', py: 'code', cs: 'code', java: 'code', c: 'code', h: 'code',
    cpp: 'code', hpp: 'code', cc: 'code', go: 'code', rs: 'code', php: 'code', rb: 'code', swift: 'code', kt: 'code', lua: 'code',
    dart: 'code', vb: 'code', pl: 'code', r: 'code', scala: 'code', sh: 'code', bash: 'code', bat: 'code', cmd: 'code', ps1: 'code',
    psm1: 'code', vue: 'code', svelte: 'code', asm: 'code', gradle: 'code', xaml: 'code', csproj: 'code', sln: 'code',
    html: 'web', htm: 'web', css: 'web', scss: 'web', sass: 'web', less: 'web', xhtml: 'web',
    json: 'data', xml: 'data', yaml: 'data', yml: 'data', toml: 'data', sql: 'data', db: 'data', sqlite: 'data', sqlite3: 'data',
    mdb: 'data', accdb: 'data', parquet: 'data', ndjson: 'data',
    txt: 'text', md: 'text', markdown: 'text', rst: 'text', tex: 'text',
    exe: 'exe', msi: 'exe', apk: 'exe', app: 'exe', appx: 'exe', msix: 'exe', jar: 'exe', com: 'exe',
    dll: 'lib', sys: 'lib', so: 'lib', dylib: 'lib', lib: 'lib', obj: 'lib', pdb: 'lib', o: 'lib',
    iso: 'disk', img: 'disk', vhd: 'disk', vhdx: 'disk', vmdk: 'disk', dmg: 'disk', bin: 'disk',
    ttf: 'font', otf: 'font', woff: 'font', woff2: 'font', eot: 'font',
    psd: 'design', ai: 'design', svg: 'design', fig: 'design', sketch: 'design', xd: 'design', eps: 'design', indd: 'design',
    epub: 'book', mobi: 'book', azw3: 'book', djvu: 'book', cbz: 'book', cbr: 'book',
    ini: 'config', cfg: 'config', conf: 'config', env: 'config', gitignore: 'config', gitattributes: 'config', lnk: 'config', reg: 'config', properties: 'config', editorconfig: 'config',
    log: 'log', crt: 'cert', cer: 'cert', pem: 'cert', pfx: 'cert', p12: 'cert', key2: 'cert',
    torrent: 'torrent', obj3d: 'model', stl: 'model', fbx: 'model', blend: 'model', '3ds': 'model', gltf: 'model', glb: 'model', dwg: 'model', dxf: 'model'
  };
  const G = {
    image: '<circle cx="12" cy="10.5" r="1.6"/><path d="M7 21l5.5-6 3.5 3 3-3.5 3 4.5"/>',
    video: '<path d="M11 9v8l7-4z" fill="#fff" stroke="none"/>',
    audio: '<path d="M14 18V9l6-1.5v8.5"/><circle cx="12" cy="18.5" r="2" fill="#fff" stroke="none"/><circle cx="18" cy="16.5" r="2" fill="#fff" stroke="none"/>',
    archive: '<path d="M16 7v3M16 12v3M16 17v2" stroke-dasharray="1.6 2.2"/><rect x="13.5" y="18" width="5" height="4" rx="1"/>',
    code: '<path d="M12.5 11l-4 4 4 4M19.5 11l4 4-4 4"/>',
    web: '<circle cx="16" cy="15" r="6"/><path d="M10 15h12M16 9c-2.5 2.5-2.5 9.5 0 12M16 9c2.5 2.5 2.5 9.5 0 12"/>',
    data: '<path d="M13 9c-2 0-2.5 1-2.5 2.5S10 14 8.5 15c1.5 1 2 1.5 2 3S11 21 13 21M19 9c2 0 2.5 1 2.5 2.500S22 14 23.5 15c-1.5 1-2 1.5-2 3S21 21 19 21"/>',
    text: '<path d="M9.5 11h13M9.5 15h13M9.5 19h8"/>',
    exe: '<rect x="9" y="10" width="14" height="11" rx="1.5"/><path d="M9 14h14"/>',
    lib: '<path d="M16 9.500l5.5 3v6L16 21.500l-5.5-3v-6z"/>',
    disk: '<circle cx="16" cy="15.5" r="6"/><circle cx="16" cy="15.5" r="1.5" fill="#fff" stroke="none"/>',
    font: '<path d="M10.5 21l5.5-12 5.5 12M12.3 17h7.4"/>',
    design: '<path d="M10 20c4-1 5-5 7-9l3 3c-4 2-8 3-10 6z"/>',
    book: '<path d="M9.5 10h5a1.5 1.5 0 011.5 1.500V21a2 2 0 00-2-2h-4.500zM22.5 10h-5a1.5 1.5 0 00-1.5 1.500V21a2 2 0 012-2h4.500z"/>',
    config: '<circle cx="16" cy="15.5" r="2.5"/><path d="M16 9.500v2M16 19.500v2M10 15.500h2M20 15.500h2"/>',
    log: '<path d="M10 11h2M14 11h8M10 15h2M14 15h8M10 19h2M14 19h5"/>',
    cert: '<circle cx="16" cy="14" r="4"/><path d="M13.5 17.500L12.5 22l3.5-1.5 3.5 1.5-1-4.5"/>',
    torrent: '<path d="M16 9v10M12 15l4 4 4-4"/>',
    model: '<path d="M16 9l6 3.300v6.400L16 22l-6-3.300v-6.400zM10 12.300l6 3.3 6-3.300M16 15.600V22"/>'
  };
  const SPECIAL = { pdf: 'PDF', word: 'DOC', excel: 'XLS', ppt: 'PPT' };

  function ext(name) {
    const n = String(name || '').trim();
    const i = n.lastIndexOf('.');
    if (i < 0) return '';
    return n.slice(i + 1).toLowerCase();
  }

  window.fileKind = name => {
    const e = ext(name);
    const lower = String(name || '').toLowerCase();
    if (!e && /^(dockerfile|makefile|license|readme)$/.test(lower)) return 'text';
    return MAP[e] || 'def';
  };

  window.fileIcon = (name, cls) => {
    const kind = window.fileKind(name);
    const color = C[kind] || C.def;
    let e = ext(name).toUpperCase();
    if (e.length > 4) e = e.slice(0, 4);
    const label = SPECIAL[kind] || e;
    const glyph = SPECIAL[kind] ? '' : (G[kind] || '');
    const fs = label.length > 3 ? 6.5 : 7.5;
    return `<svg class="ftype ${cls || ''}" viewBox="0 0 32 36" aria-hidden="true">` +
      `<path d="M6 2h14l8 8v22a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z" fill="${color}"/>` +
      `<path d="M20 2l8 8h-6a2 2 0 0 1-2-2z" fill="#fff" fill-opacity=".38"/>` +
      (glyph ? `<g transform="translate(0 -1)" fill="none" stroke="#fff" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">${glyph}</g>` : '') +
      (label ? `<text x="16" y="${glyph ? 30 : 24}" text-anchor="middle" font-family="Segoe UI,Arial,sans-serif" font-weight="700" font-size="${glyph ? fs : 9}" fill="#fff">${label.replace(/[<&>]/g, '')}</text>` : '') +
      `</svg>`;
  };
})();
