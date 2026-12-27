"use strict";

// Line icons drawn for this project on a 24 × 24 grid, stroked with the
// current text color. They are built as SVG nodes: no file to fetch, nothing
// inline that the CSP would block.
const ICONS = {
  overview: ["M3.3 18a10 10 0 1 1 17.4 0", "M12 14l4.5-4.5", "M12 14h.01"],
  drive: ["M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z", "M3 14h18", "M7 17h.01", "M11 17h.01"],
  smart: ["M3 12h4l2-5 4 10 2-5h6"],
  history: ["M3 3v18h18", "M7 15l4-4 3 3 5-6"],
  settings: ["M4 6h9", "M17 6h3", "M15 4v4", "M4 12h3", "M11 12h9", "M9 10v4", "M4 18h11", "M19 18h1", "M17 16v4"],
  security: ["M6 11h12a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1z", "M8 11V7a4 4 0 0 1 8 0v4"],
  logs: ["M4 6h16", "M4 10h16", "M4 14h10", "M4 18h7"],
  restart: ["M3 12a9 9 0 1 0 2.6-6.4", "M3 4v5h5"],
  warning: ["M12 3.5l9.5 16.5h-19z", "M12 10v4", "M12 17h.01"],
  error: ["M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z", "M15 9l-6 6", "M9 9l6 6"],
  info: ["M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z", "M12 11v6", "M12 7.5h.01"],
  check: ["M5 12.5l4.5 4.5L19 7.5"],
  moon: ["M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z"],
  logout: ["M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4", "M16 17l5-5-5-5", "M21 12H9"],
  bell: ["M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z", "M10 21h4"],
  backup: ["M4 7h16v13H4z", "M3 4h18v3H3z", "M10 11h4"],
  download: ["M12 4v11", "M7 10l5 5 5-5", "M5 20h14"],
  upload: ["M12 15V4", "M7 9l5-5 5 5", "M5 20h14"],
  arrow_left: ["M19 12H5", "M11 6l-6 6 6 6"],
  arrow_right: ["M5 12h14", "M13 6l6 6-6 6"],
  trend_up: ["M4 17l6-6 4 4 6-7", "M15 8h5v5"],
  trend_down: ["M4 7l6 6 4-4 6 7", "M15 16h5v-5"],
  chevron: ["M9 6l6 6-6 6"],
  tag: ["M3 12V4h8l9.5 9.5-8 8z", "M7.5 7.5h.01"],
  pin: ["M9 3h6l-1 6 3 3v2H7v-2l3-3z", "M12 14v7"],
  rows: ["M4 5h16", "M4 9.5h16", "M4 14h16", "M4 18.5h16"],
  calendar: ["M4 6h16v15H4z", "M4 10h16", "M8 3v4", "M16 3v4", "M8 14h2", "M14 14h2", "M8 17h2"],
  grip: ["M9 6h.01", "M15 6h.01", "M9 12h.01", "M15 12h.01", "M9 18h.01", "M15 18h.01"],
  sun: ["M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z", "M12 2v2", "M12 20v2", "M4.9 4.9l1.4 1.4", "M17.7 17.7l1.4 1.4", "M2 12h2", "M20 12h2", "M4.9 19.1l1.4-1.4", "M17.7 6.3l1.4-1.4"],
  menu: ["M4 6h16", "M4 12h16", "M4 18h16"],
  close: ["M6 6l12 12", "M18 6L6 18"],
  plus: ["M12 5v14", "M5 12h14"],
  play: ["M7 4.5v15l12-7.5z"],
  pause: ["M8 5v14", "M16 5v14"],
  more: ["M5 12h.01", "M12 12h.01", "M19 12h.01"],
  external: ["M14 4h6v6", "M20 4l-9 9", "M18 13.5V19a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5.5"],
  folder: ["M3 6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"],
  file: ["M6 3h8l4 4v14H6z", "M14 3v4h4"],
  storage: ["M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3z", "M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6", "M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"],
  plans: ["M8 6h12", "M8 12h12", "M8 18h12", "M4 6h.01", "M4 12h.01", "M4 18h.01"],
  search: ["M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14z", "M20 20l-4-4"],
  sort: ["M7 4v16", "M3 16l4 4 4-4", "M14 6h7", "M14 12h5", "M14 18h3"],
  people: ["M9 11a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7z", "M2.5 20a6.5 6.5 0 0 1 13 0", "M16 4.5a3.5 3.5 0 0 1 0 6.5", "M18 14a6.5 6.5 0 0 1 3.5 6"],
  key: ["M8 15a4 4 0 1 0 0-8 4 4 0 0 0 0 8z", "M11 11h10", "M18 11v3", "M15 11v2"],
  shield: ["M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z", "M9 12l2 2 4-4"],
  refresh: ["M20 12a8 8 0 1 1-2.3-5.7", "M20 4v5h-5"],
  trash: ["M4 7h16", "M10 11v6", "M14 11v6", "M6 7l1 13h10l1-13", "M9 7V4h6v3"],
  edit: ["M4 20h4L19 9l-4-4L4 16z", "M13 7l4 4"],
  eye: ["M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z", "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z"],
  restore: ["M3 12a9 9 0 1 0 3-6.7", "M3 4v4h4", "M12 8v4l3 2"],
  cloud: ["M7 18a4 4 0 0 1-.6-8A6 6 0 0 1 18 9a4.5 4.5 0 0 1-.5 9z"],
  server: ["M4 4h16v6H4z", "M4 14h16v6H4z", "M8 7h.01", "M8 17h.01"],
  bucket: ["M4 6h16l-2 14H6z", "M4 6c0-1.1 3.6-2 8-2s8 .9 8 2"],
  activity: ["M3 12h4l2-5 4 10 2-5h6"],
  copy: ["M9 9h11v11H9z", "M5 15H4V4h11v1"],
  print: ["M7 9V3h10v6", "M6 18H4v-7h16v7h-2", "M7 14h10v7H7z"],
  dashboard: ["M3.3 18a10 10 0 1 1 17.4 0", "M12 14l4.5-4.5", "M12 14h.01"],
  contrast: ["M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z", "M12 3v18", "M12 3a9 9 0 0 1 0 18z"],
};

// An <svg> for the named icon, hidden from screen readers (the text next to it says what it is).
function icon(name, extraClass = "") {
  const NS = "http://www.w3.org/2000/svg";
  const node = document.createElementNS(NS, "svg");
  node.setAttribute("viewBox", "0 0 24 24");
  node.setAttribute("class", `icon icon-${name} ${extraClass}`.trim());
  node.setAttribute("aria-hidden", "true");
  node.setAttribute("focusable", "false");
  for (const part of ICONS[name] || []) {
    const path = document.createElementNS(NS, "path");
    path.setAttribute("d", typeof part === "string" ? part : part.d);
    if (typeof part !== "string" && part.transform) path.setAttribute("transform", part.transform);
    node.append(path);
  }
  return node;
}

// A brand's logo: one filled path on the 24×24 grid of web/brands.json.
function brandMark(d) {
  const NS = "http://www.w3.org/2000/svg";
  const node = document.createElementNS(NS, "svg");
  node.setAttribute("viewBox", "0 0 24 24");
  node.setAttribute("class", "brand-mark");
  node.setAttribute("aria-hidden", "true");
  node.setAttribute("focusable", "false");
  const path = document.createElementNS(NS, "path");
  path.setAttribute("d", d);
  node.append(path);
  return node;
}

// Put the icon named by data-icon in front of the text of every such element.
function applyIcons(root) {
  for (const node of root.querySelectorAll("[data-icon]")) {
    if (node.querySelector(":scope > svg.icon")) continue;
    node.prepend(icon(node.dataset.icon));
  }
}
