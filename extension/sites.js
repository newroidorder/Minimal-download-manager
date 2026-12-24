// Sites where the extension is turned off (popup button), kept in
// chrome.storage.local as offSites: ['example.com', ...].
// A classic script, so the content script can load it too.

// The name a page is turned off under: its host without "www.", or '' for
// pages the extension never runs on (chrome://, files...).
globalThis.siteOf = (url) => {
  try {
    const u = new URL(url);
    return /^https?:$/.test(u.protocol) ? u.hostname.replace(/^www\./, '') : '';
  } catch { return ''; }
};

// "example.com" also covers its subdomains.
globalThis.siteMatches = (site, url) => {
  const host = siteOf(url);
  return host === site || host.endsWith(`.${site}`);
};

globalThis.isOff = (offSites, url) => (offSites || []).some((s) => siteMatches(s, url));

// For content scripts: this frame and the pages around it, so turning a site
// off covers the frames embedded in it.
globalThis.pageIsOff = (offSites) => [location.href, ...location.ancestorOrigins].some((p) => isOff(offSites, p));
