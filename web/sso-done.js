"use strict";

// The end of a sign-in again at the provider, in the window the page opened for it: the
// page sees the session confirmed by itself; this window closes, or says it can be closed.
document.addEventListener("DOMContentLoaded", async () => {
  window.close();
  await loadI18n();
});
