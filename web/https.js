// FORCE_HTTPS: the server answers plain HTTP with this page. The browser goes to the
// same address over HTTPS, built from its own location, never from a header the
// server was sent.
//
// A browser that is already on HTTPS got this page from a reverse proxy that speaks
// plain HTTP to the server without X-Forwarded-Proto: going to the same address again
// would reload this page for ever, so it says what the proxy lacks and stays.
"use strict";

(function () {
  if (location.protocol === "https:") {
    const link = document.getElementById("https-link");
    if (link) link.hidden = true;
    const proxy = document.getElementById("https-proxy");
    if (proxy) proxy.hidden = false;
    return;
  }
  const target = `https://${location.host}${location.pathname}${location.search}${location.hash}`;
  const link = document.getElementById("https-link");
  if (link) {
    link.href = target;
    link.textContent = target;
  }
  location.replace(target);
})();
