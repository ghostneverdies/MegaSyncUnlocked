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

  // ---- Language / tool marks -------------------------------------------------------------
  // Each mark is drawn in white (plus a few accent colours) on a coloured page, inside the
  // 32x36 page, centred around (16,21). They are simplified originals that hint at the
  // well-known logos, not copies of them.
  const sw = (w, extra) => `fill="none" stroke="#fff" stroke-width="${w}" stroke-linecap="round" stroke-linejoin="round" ${extra || ''}`;
  const T = (t, x, y, size, fill, extra) =>
    `<text x="${x}" y="${y}" text-anchor="middle" font-family="Segoe UI,Arial,sans-serif" font-weight="800" font-size="${size}" fill="${fill || '#fff'}" ${extra || ''}>${t}</text>`;
  const pts = a => a.map(p => p[0].toFixed(2) + ',' + p[1].toFixed(2)).join(' ');
  const hexagon = (r, fill, stroke) => {
    const a = [];
    for (let i = 0; i < 6; i++) { const t = Math.PI / 180 * (60 * i - 90); a.push([16 + r * Math.cos(t), 21 + r * Math.sin(t)]); }
    return stroke ? `<polygon points="${pts(a)}" ${sw(1.9)}/>` : `<polygon points="${pts(a)}" fill="${fill || '#fff'}" stroke-linejoin="round"/>`;
  };
  const gearShape = (ro, ri, n) => {
    const a = [], step = Math.PI * 2 / n;
    for (let i = 0; i < n; i++) {
      const t = i * step - Math.PI / 2;
      const w = step * 0.26, v = step * 0.2;
      a.push([16 + ri * Math.cos(t - step / 2 + v), 21 + ri * Math.sin(t - step / 2 + v)]);
      a.push([16 + ro * Math.cos(t - w), 21 + ro * Math.sin(t - w)]);
      a.push([16 + ro * Math.cos(t + w), 21 + ro * Math.sin(t + w)]);
      a.push([16 + ri * Math.cos(t + step / 2 - v), 21 + ri * Math.sin(t + step / 2 - v)]);
    }
    return `<polygon points="${pts(a)}" fill="#fff" stroke="#fff" stroke-width=".6" stroke-linejoin="round"/>`;
  };
  const term = (bg) => `<rect x="7" y="12.500" width="18" height="15" rx="2.200" ${sw(1.7)}/><path d="M10.500 17.500l3.500 3-3.500 3M16 24h5" ${sw(1.7)}/>`;
  const shield = (bg, label) => `<path d="M9.500 12.500h13l-1.200 13.500L16 27.800 10.700 26z" fill="#fff"/>` + T(label, 16, 23.600, 10.500, bg);
  const dotnet = T('.NET', 16, 24, 8.600);
  const mdMark = `<rect x="7.500" y="14" width="17" height="13" rx="2.200" ${sw(1.7)}/>` + T('M', 13.300, 23.600, 8) + `<path d="M20 17.500v5.500m-2.300-2.300l2.300 2.300 2.300-2.300" ${sw(1.5)}/>`;

  const BRAND = {
    rust:   { bg: '#a8431b', mark: () => gearShape(10, 8.100, 12) + `<circle cx="16" cy="21" r="5.600" fill="#a8431b"/>` + T('R', 16, 24.600, 9.500) },
    r:      { bg: '#2563b0', mark: () => `<ellipse cx="16" cy="21" rx="10.500" ry="7.600" fill="#fff" fill-opacity=".28"/>` + T('R', 16, 26.200, 14) },
    csharp: { bg: '#68217a', mark: () => hexagon(10.500) + T('C#', 16, 24.600, 9.200, '#68217a') },
    cpp:    { bg: '#00599c', mark: () => hexagon(10.500) + T('C++', 16, 24.200, 7.400, '#00599c') },
    c:      { bg: '#3f5aa8', mark: () => hexagon(10.500) + T('C', 16, 25.600, 12, '#3f5aa8') },
    python: { bg: '#2b5b84', mark: () =>
      `<rect x="14" y="17" width="10.500" height="10.500" rx="3.600" fill="#ffd43b" stroke="#2b5b84" stroke-width="1"/>` +
      `<rect x="7.500" y="12.500" width="10.500" height="10.500" rx="3.600" fill="#fff" stroke="#2b5b84" stroke-width="1"/>` +
      `<circle cx="11.200" cy="15.800" r="1" fill="#2b5b84"/><circle cx="20.800" cy="24.200" r="1" fill="#2b5b84"/>` },
    js:     { bg: '#e8c91a', mark: () => T('JS', 16, 27, 13, '#2c2c2c') },
    ts:     { bg: '#2f74c0', mark: () => T('TS', 16, 27, 13) },
    java:   { bg: '#d9680f', mark: () =>
      `<path d="M9.500 18h11v4.500a4 4 0 0 1-4 4h-3a4 4 0 0 1-4-4z" fill="#fff"/><path d="M20.500 19.200h1.300a2.300 2.300 0 0 1 0 4.600h-1.800" ${sw(1.5)}/>` +
      `<path d="M12.500 15c-1.200-1.600 1.200-2.200 0-3.800M16.500 15c-1.200-1.600 1.200-2.200 0-3.800" ${sw(1.4)}/><path d="M8.500 28.600h14" ${sw(1.5)}/>` },
    go:     { bg: '#00a7c7', mark: () => T('GO', 19, 25.200, 10) + `<path d="M7 20.500h3.600M8.200 23.600h2.400M7 26.700h3.600" ${sw(1.3)}/>` },
    php:    { bg: '#6c70a8', mark: () => `<ellipse cx="16" cy="21" rx="11" ry="6.800" fill="#fff" fill-opacity=".25" stroke="#fff" stroke-width="1.4"/>` + T('php', 16, 24.200, 9.400, '#fff', 'font-style="italic"') },
    ruby:   { bg: '#b3262a', mark: () => `<path d="M10 17.500l3-4.500h6l3 4.500L16 28.200z" fill="#fff"/><path d="M10 17.500h12M13 13l3 4.500L19 13M16 17.500v10.700" fill="none" stroke="#b3262a" stroke-width="1" stroke-linejoin="round"/>` },
    swift:  { bg: '#e8503a', mark: () => `<path d="M23.500 13.500c-3.400 3.400-7.600 6.700-13 8.100 1.800 2 4.800 2.800 7.300 1.800 1.400-.6 2.400-1.600 3-2.600.6 1.500.5 3.200-.2 4.600 2.900-2.600 3.700-7.700 2.900-11.900z" fill="#fff"/>` },
    kotlin: { bg: '#7f52ff', mark: () => `<path d="M9 12.500h14L16 20.300 23 28H9z" fill="#fff"/>` },
    dart:   { bg: '#0f7cc2', mark: () => `<path d="M16 11l9.500 10-9.500 10-9.500-10z" fill="#fff"/>` + T('D', 16, 25.400, 11.500, '#0f7cc2') },
    html:   { bg: '#e0501f', mark: () => shield('#e0501f', '5') },
    css:    { bg: '#1670b5', mark: () => shield('#1670b5', '3') },
    scss:   { bg: '#c6538c', mark: () => shield('#c6538c', 'S') },
    less:   { bg: '#1d365d', mark: () => shield('#1d365d', 'L') },
    json:   { bg: '#4d5b6b', mark: () => `<path d="M13.500 12.500c-2.800 0-2.800 1.600-2.800 3.200s0 2.800-2.200 3.300c2.200.5 2.200 1.700 2.200 3.300s0 3.200 2.800 3.200M18.500 12.500c2.800 0 2.800 1.600 2.800 3.200s0 2.800 2.200 3.300c-2.200.5-2.200 1.700-2.200 3.300s0 3.200-2.800 3.200" ${sw(1.7)} transform="translate(0 2.200)"/>` },
    xml:    { bg: '#d9731a', mark: () => `<path d="M12.500 14l-5 7 5 7M19.500 14l5 7-5 7M17.300 13l-2.600 16" ${sw(1.7)}/>` },
    yaml:   { bg: '#b23a3a', mark: () => T('YML', 16, 24.200, 8.600) },
    md:     { bg: '#3b4a5a', mark: () => mdMark },
    sql:    { bg: '#d9822b', mark: () => `<ellipse cx="16" cy="14.500" rx="7.200" ry="2.600" ${sw(1.6)}/><path d="M8.800 14.500v12c0 1.500 3.200 2.600 7.200 2.600s7.200-1.100 7.200-2.600v-12M8.800 20.500c0 1.500 3.200 2.600 7.200 2.600s7.200-1.100 7.200-2.600" ${sw(1.6)}/>` },
    sh:     { bg: '#3f8a2c', mark: () => term() },
    bat:    { bg: '#4b5563', mark: () => term() },
    ps:     { bg: '#1e3a8a', mark: () => term() },
    docker: { bg: '#2188d9', mark: () =>
      `<g fill="#fff"><rect x="12" y="14" width="3.200" height="3" rx=".4"/><rect x="15.700" y="14" width="3.200" height="3" rx=".4"/><rect x="8.300" y="17.500" width="3.200" height="3" rx=".4"/><rect x="12" y="17.500" width="3.200" height="3" rx=".4"/><rect x="15.700" y="17.500" width="3.200" height="3" rx=".4"/><rect x="19.400" y="17.500" width="3.200" height="3" rx=".4"/></g>` +
      `<path d="M6.500 22h19c1.800 0 2.800-1.100 3.100-2-1.100-.5-2.300-.2-2.900.6-.2-1.100-1-1.800-1.900-2.100-.3 1.300-.9 1.700-1.400 2.100H6.500c.2 3.600 2.600 6.400 8.500 6.400 5.400 0 8.400-2.100 10-5.600" fill="#fff"/>` },
    git:    { bg: '#e04b2c', mark: () => `<path d="M16 11.500l9 9.500-9 9.500-9-9.500z" fill="#fff"/><g fill="#e04b2c"><circle cx="13.800" cy="18.200" r="1.500"/><circle cx="13.800" cy="24" r="1.500"/><circle cx="18.800" cy="20.800" r="1.500"/></g><path d="M13.800 18.200v5.800M13.800 21.600c0-1.200 2-.8 5-.8" fill="none" stroke="#e04b2c" stroke-width="1.100"/>` },
    node:   { bg: '#3c873a', mark: () => hexagon(10.500, '', true) + T('JS', 16, 23.700, 7.600) },
    react:  { bg: '#20232a', mark: () => `<g fill="none" stroke="#61dafb" stroke-width="1.300"><ellipse cx="16" cy="21" rx="10.200" ry="4"/><ellipse cx="16" cy="21" rx="10.200" ry="4" transform="rotate(60 16 21)"/><ellipse cx="16" cy="21" rx="10.200" ry="4" transform="rotate(120 16 21)"/></g><circle cx="16" cy="21" r="1.900" fill="#61dafb"/>` },
    vue:    { bg: '#35495e', mark: () => `<path d="M7.500 13h4.200l4.300 7.600 4.300-7.600h4.200L16 28z" fill="#41b883"/><path d="M12 13l4 7 4-7h-3l-1 1.900-1-1.900z" fill="#35495e"/>` },
    svelte: { bg: '#e8441a', mark: () => T('S', 16, 27.400, 17, '#fff', 'font-style="italic"') },
    lua:    { bg: '#16167a', mark: () => `<circle cx="16" cy="21" r="8.500" fill="#fff"/><circle cx="19.600" cy="17.500" r="3.200" fill="#16167a"/><circle cx="23.200" cy="14.200" r="2.300" fill="#fff" stroke="#16167a" stroke-width="1"/>` },
    scala:  { bg: '#c8323a', mark: () => `<path d="M9 14c4.500-1.600 9.500-1.600 14 0v4c-4.500-1.600-9.500-1.600-14 0zM9 19.500c4.500-1.600 9.500-1.600 14 0v4c-4.500-1.600-9.500-1.600-14 0zM9 25c4.500-1.600 9.500-1.600 14 0v3.200c-4.500-1.600-9.500-1.600-14 0z" fill="#fff"/>` },
    dotnet: { bg: '#512bd4', mark: () => dotnet },
    fsharp: { bg: '#378bba', mark: () => T('F#', 16, 26, 12) },
    vb:     { bg: '#5c2d91', mark: () => T('VB', 16, 26.200, 12) },
    asm:    { bg: '#5f6b7a', mark: () => `<rect x="10.500" y="15.500" width="11" height="11" rx="1.600" ${sw(1.6)}/><path d="M13.500 12.500v3M16 12.500v3M18.500 12.500v3M13.500 26.500v3M16 26.500v3M18.500 26.500v3M7.500 18.500h3M7.500 21h3M7.500 23.500h3M21.500 18.500h3M21.500 21h3M21.500 23.500h3" ${sw(1.3)}/><circle cx="16" cy="21" r="1.700" fill="#fff"/>` },
    ipynb:  { bg: '#e8731c', mark: () => `<circle cx="16" cy="21" r="6.200" ${sw(1.7)}/><circle cx="9.200" cy="14.200" r="1.700" fill="#fff"/><circle cx="22.800" cy="27.800" r="1.700" fill="#fff"/><circle cx="23.500" cy="14.500" r="1.200" fill="#fff"/>` },
    haskell:{ bg: '#5e5086', mark: () => T('&#955;', 16, 28.500, 20) },
    elixir: { bg: '#4b275f', mark: () => `<path d="M16 11.500c4.300 4.300 6.500 7.600 6.500 11a6.500 6.500 0 0 1-13 0c0-3 2-6.200 6.500-11z" fill="#fff"/><path d="M13.200 23.500c.3 1.700 1.400 2.700 2.800 2.800" fill="none" stroke="#4b275f" stroke-width="1.300" stroke-linecap="round"/>` }
  };

  const BRAND_EXT = {
    rs: 'rust', r: 'r', rmd: 'r', rdata: 'r', rds: 'r', cs: 'csharp', csx: 'csharp', cpp: 'cpp', cc: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp', hxx: 'cpp',
    c: 'c', h: 'c', py: 'python', pyw: 'python', pyc: 'python', pyi: 'python', js: 'js', mjs: 'js', cjs: 'js', ts: 'ts', mts: 'ts', cts: 'ts',
    jsx: 'react', tsx: 'react', java: 'java', class: 'java', go: 'go', php: 'php', rb: 'ruby', swift: 'swift', kt: 'kotlin', kts: 'kotlin',
    dart: 'dart', html: 'html', htm: 'html', xhtml: 'html', css: 'css', scss: 'scss', sass: 'scss', less: 'less',
    json: 'json', jsonc: 'json', geojson: 'json', ndjson: 'json', xml: 'xml', yml: 'yaml', yaml: 'yaml', md: 'md', markdown: 'md',
    sql: 'sql', sh: 'sh', bash: 'sh', zsh: 'sh', fish: 'sh', bat: 'bat', cmd: 'bat', ps1: 'ps', psm1: 'ps', psd1: 'ps',
    dockerfile: 'docker', gitignore: 'git', gitattributes: 'git', gitmodules: 'git', vue: 'vue', svelte: 'svelte', lua: 'lua', scala: 'scala',
    xaml: 'dotnet', csproj: 'dotnet', sln: 'dotnet', props: 'dotnet', targets: 'dotnet', vbproj: 'dotnet', fsproj: 'dotnet', razor: 'dotnet', cshtml: 'dotnet', resx: 'dotnet', nuspec: 'dotnet',
    fs: 'fsharp', fsx: 'fsharp', vb: 'vb', asm: 'asm', s: 'asm', ipynb: 'ipynb', hs: 'haskell', lhs: 'haskell', ex: 'elixir', exs: 'elixir'
  };

  // Well-known file names that matter more than their extension.
  const BRAND_NAME = {
    'dockerfile': 'docker', 'docker-compose.yml': 'docker', 'docker-compose.yaml': 'docker', '.dockerignore': 'docker',
    'package.json': 'node', 'package-lock.json': 'node', '.nvmrc': 'node', '.npmrc': 'node',
    'cargo.toml': 'rust', 'cargo.lock': 'rust', 'go.mod': 'go', 'go.sum': 'go',
    'requirements.txt': 'python', 'pyproject.toml': 'python', 'gemfile': 'ruby', 'gemfile.lock': 'ruby', 'composer.json': 'php',
    'readme': 'md', 'readme.md': 'md', '.gitignore': 'git', '.gitattributes': 'git'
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

  function brandOf(name) {
    const lower = String(name || '').trim().toLowerCase();
    const base = lower.split(/[\\/]/).pop();
    return BRAND_NAME[base] || BRAND_EXT[ext(name)] || (BRAND_EXT[base] && !ext(name) ? BRAND_EXT[base] : null);
  }

  const PAGE = (color) =>
    `<path d="M6 2h14l8 8v22a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z" fill="${color}"/>` +
    `<path d="M20 2l8 8h-6a2 2 0 0 1-2-2z" fill="#fff" fill-opacity=".38"/>`;

  window.fileBrand = brandOf;

  window.fileIcon = (name, cls) => {
    const brand = brandOf(name);
    if (brand && BRAND[brand]) {
      const b = BRAND[brand];
      return `<svg class="ftype ${cls || ''}" viewBox="0 0 32 36" aria-hidden="true">${PAGE(b.bg)}${b.mark()}</svg>`;
    }
    const kind = window.fileKind(name);
    const color = C[kind] || C.def;
    let e = ext(name).toUpperCase();
    if (e.length > 4) e = e.slice(0, 4);
    const label = SPECIAL[kind] || e;
    const glyph = SPECIAL[kind] ? '' : (G[kind] || '');
    const fs = label.length > 3 ? 6.5 : 7.5;
    return `<svg class="ftype ${cls || ''}" viewBox="0 0 32 36" aria-hidden="true">` +
      PAGE(color) +
      (glyph ? `<g transform="translate(0 -1)" fill="none" stroke="#fff" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">${glyph}</g>` : '') +
      (label ? `<text x="16" y="${glyph ? 30 : 24}" text-anchor="middle" font-family="Segoe UI,Arial,sans-serif" font-weight="700" font-size="${glyph ? fs : 9}" fill="#fff">${label.replace(/[<&>]/g, '')}</text>` : '') +
      `</svg>`;
  };
})();
