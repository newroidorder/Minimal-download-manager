// The "Download video" panel: shows over a video when it starts playing and
// lists the qualities to save as MP4. The program finds them (yt-dlp), so it
// works the same on sites that serve plain files and on those that stream.

(() => {
  const pt = chrome.i18n.getUILanguage().startsWith('pt');
  const T = pt ? {
    get: 'Baixar vídeo', close: 'Fechar', looking: 'Procurando qualidades…', best: 'Melhor qualidade', sent: 'Enviado ao Minimal Download Manager',
    retry: 'Tentar de novo', 'not-running': 'Abra o Minimal Download Manager e tente de novo.', 'not-found': 'Não encontrei um vídeo para baixar aqui.',
    live: 'Transmissões ao vivo não podem ser baixadas.', drm: 'Este vídeo é protegido (DRM) e não pode ser baixado.',
    'no-tool': 'Falta o yt-dlp. No Terminal do Windows, rode: winget install yt-dlp.yt-dlp — depois feche e abra o Minimal Download Manager.',
    old: 'Atualize o Minimal Download Manager para baixar vídeos.', failed: 'Não deu certo:'
  } : {
    get: 'Download video', close: 'Close', looking: 'Looking for qualities…', best: 'Best quality', sent: 'Sent to Minimal Download Manager',
    retry: 'Try again', 'not-running': 'Open Minimal Download Manager and try again.', 'not-found': 'No video to download was found here.',
    live: 'Live streams can’t be downloaded.', drm: 'This video is protected (DRM) and can’t be downloaded.',
    'no-tool': 'yt-dlp is missing. In Windows Terminal, run: winget install yt-dlp.yt-dlp — then close and reopen Minimal Download Manager.',
    old: 'Update Minimal Download Manager to download videos.', failed: 'It didn’t work:'
  };
  const MIN_WIDTH = 200, MIN_HEIGHT = 110, MIN_SECONDS = 5;

  const CSS = `
    :host { all: initial; position: fixed; z-index: 2147483647; }
    :host([hidden]) { display: none; }
    div, button { font: 13px/1.4 "Segoe UI", system-ui, sans-serif; box-sizing: border-box; }
    .panel { width: max-content; max-width: 280px; background: #1a1e26; color: #e3e7ee; border: 1px solid #3a4150; border-radius: 8px; box-shadow: 0 4px 16px rgba(0,0,0,.4); overflow: hidden; }
    .bar { display: flex; }
    button { border: 0; background: none; color: inherit; cursor: pointer; padding: 8px 12px; text-align: left; }
    button:hover { background: #2f3542; }
    button:focus-visible { outline: 2px solid #4ea1f3; outline-offset: -2px; }
    .get { flex: 1; font-weight: 600; }
    .x { color: #a9b2c1; }
    .body { border-top: 1px solid #3a4150; max-height: 260px; overflow: auto; }
    .body:empty { display: none; }
    .body button { display: flex; justify-content: space-between; gap: 24px; width: 100%; }
    .size { color: #a9b2c1; }
    .text { padding: 8px 12px; overflow-wrap: anywhere; }`;

  const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
  const size = (n) => (n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(n / 1e6))} MB`);
  const ask = async (msg) => {
    const r = await chrome.runtime.sendMessage(msg);
    if (r?.error) throw new Error(r.error);
    return r;
  };

  const loadedAt = new WeakMap(); // video -> when it began loading what it plays now
  let closedOn = null;            // address where the user closed the panel
  let video = null, host = null, body = null, timer = null;
  let page = '', search = 0; // the address the panel's content is about; the latest search

  function build() {
    host = document.createElement('mdm-video');
    const root = host.attachShadow({ mode: 'closed' });
    const sheet = new CSSStyleSheet(); // allowed even where the page forbids inline styles
    sheet.replaceSync(CSS);
    root.adoptedStyleSheets = [sheet];
    const panel = el('div', 'panel'), bar = el('div', 'bar'), get = el('button', 'get', `⬇  ${T.get}`), x = el('button', 'x', '✕');
    body = el('div', 'body');
    body.setAttribute('role', 'status');
    x.setAttribute('aria-label', T.close);
    onClick(get, look);
    onClick(x, () => { closedOn = location.href; hide(); });
    bar.append(get, x);
    panel.append(bar, body);
    root.append(panel);
    // The page's own shortcuts and click handlers don't see what happens here.
    for (const t of ['click', 'dblclick', 'mousedown', 'mouseup', 'pointerdown', 'pointerup', 'touchstart', 'keydown', 'keyup']) host.addEventListener(t, (e) => e.stopPropagation());
  }
  // Only real clicks: a page can't press the button by script.
  const onClick = (b, fn) => b.addEventListener('click', (e) => { if (e.isTrusted) fn(); });

  function place() {
    const r = video?.isConnected && video.getBoundingClientRect();
    if (!r || location.href === closedOn) return hide();
    if (location.href !== page) clear(); // sites like YouTube go to the next video without loading a page
    const seen = r.width >= MIN_WIDTH && r.height >= MIN_HEIGHT && r.bottom > 40 && r.top < innerHeight - 40 && r.right > 40 && r.left < innerWidth - 40;
    host.hidden = !seen;
    if (!seen) return;
    host.style.top = `${Math.max(8, r.top + 8)}px`;
    host.style.right = `${Math.max(8, document.documentElement.clientWidth - r.right + 8)}px`;
  }

  function clear() {
    page = location.href;
    search++;
    body.replaceChildren();
  }

  function hide() {
    clearInterval(timer);
    timer = null;
    video = null;
    search++;
    host?.remove();
  }

  async function show(v) {
    if (v === video && timer) return;
    // In use: an ad starting next to the video doesn't take the panel away.
    if (timer && video.isConnected && location.href === page && body.childElementCount) return;
    const r = v.getBoundingClientRect();
    if (r.width < MIN_WIDTH || r.height < MIN_HEIGHT || v.duration < MIN_SECONDS || (v.muted && v.loop)) return; // previews, ads, moving pictures
    if (location.href === closedOn) return;
    const { offSites } = await chrome.storage.local.get('offSites');
    if (pageIsOff(offSites)) return;
    if (!host) build();
    video = v;
    clear();
    document.documentElement.append(host);
    clearInterval(timer);
    timer = setInterval(place, 300);
    place();
  }

  function say(text, again) {
    body.replaceChildren(el('div', 'text', text));
    if (again) { const b = el('button', null, T.retry); onClick(b, look); body.append(b); }
  }

  async function look() {
    const v = video, mine = ++search;
    say(T.looking);
    try {
      const media = /^https?:/.test(v.currentSrc) ? v.currentSrc : null;
      const found = await ask({ type: 'video-info', since: (loadedAt.get(v) ?? 0) - 10_000, media });
      if (mine !== search) return; // closed, or another video by now
      body.replaceChildren(...found.options.map((o) => {
        const b = el('button');
        b.append(el('span', null, o.height ? `MP4 ${o.height}p` : `MP4 · ${T.best}`), el('span', 'size', o.size ? `~${size(o.size)}` : ''));
        onClick(b, async () => {
          try {
            await ask({ type: 'video-download', found: { ...found, options: undefined }, height: o.height });
            say(T.sent);
          } catch (e) { problem(e); }
        });
        return b;
      }));
    } catch (e) {
      if (mine === search) problem(e);
    }
  }

  function problem(e) {
    const m = e.message;
    if (m === 'unknown request') say(T.old);
    else say(T[m] || `${T.failed} ${m}`, !['live', 'drm'].includes(m));
  }

  // Media events don't bubble, but they can be caught on the way down.
  function watch(root) {
    root.addEventListener('loadstart', (e) => loadedAt.set(e.target, Date.now()), true);
    root.addEventListener('playing', (e) => { if (e.target instanceof HTMLVideoElement) show(e.target); }, true);
    for (const v of root.querySelectorAll('video')) if (!v.paused && v.readyState > 2) show(v);
  }
  watch(document);

  // Players inside shadow roots keep their events to themselves. We look for
  // them once at the start and when the service worker sees the page load media.
  const watched = new WeakSet();
  function findShadows(root) {
    for (const e of root.querySelectorAll('*')) {
      const s = e !== host && chrome.dom.openOrClosedShadowRoot(e);
      if (!s) continue;
      if (!watched.has(s)) { watched.add(s); watch(s); }
      findShadows(s);
    }
  }
  let scan = null;
  const scanSoon = () => { scan ??= setTimeout(() => { scan = null; findShadows(document); }, 1000); };
  scanSoon();
  chrome.runtime.onMessage.addListener((m) => { if (m?.type === 'media-seen') scanSoon(); });

  chrome.storage.onChanged.addListener((c) => { if (c.offSites && pageIsOff(c.offSites.newValue)) hide(); });
})();
