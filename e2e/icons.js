// @ts-check
// The PNG icons of the page, drawn from web/logo.svg by Playwright's Chromium: what a phone or a
// browser shows for QuickRest installed as an app, or added to a home screen. Run it again when
// the logo changes, from this folder:
//
//   node icons.js
//
// An icon "any" is the logo as it is, its corners transparent. The others fill their square with
// the logo's background: Android cuts a maskable icon to a shape of its own and keeps for sure
// only the circle of 80% of the side in the middle, so the drawing is shrunk into it; an iPhone
// fills what is transparent with black, and rounds the corners itself.
const fs = require("node:fs");
const path = require("node:path");
const { chromium } = require("@playwright/test");

// The folder of the page's files, which the binary embeds.
const WEB = path.resolve(__dirname, "..", "web");
// Each icon: its file, its side in pixels and, for an icon that fills its square, the share of
// the side the logo's own square takes, centered on its drawing.
const ICONS = [
  { file: "icon-192.png", side: 192 },
  { file: "icon-512.png", side: 512 },
  { file: "icon-maskable-512.png", side: 512, logo: 0.7 },
  { file: "apple-touch-icon.png", side: 180, logo: 0.8 },
];

/** Draw every icon of ICONS into WEB, in a Chromium closed afterwards even after an error. */
async function draw() {
  const logo = fs.readFileSync(path.join(WEB, "logo.svg"), "utf8");
  const browser = await chromium.launch();
  try {
    await drawEach(await browser.newPage({ deviceScaleFactor: 1 }), logo);
  } finally {
    await browser.close();
  }
}

/** Draw every icon of ICONS into WEB from the logo's SVG, with page. */
async function drawEach(page, logo) {
  for (const icon of ICONS) {
    await page.setContent(`<!doctype html><style>body { margin: 0 } svg { display: block }</style>${logo}`);
    await page.evaluate(({ side, share }) => {
      const svg = /** @type {SVGSVGElement} */ (document.querySelector("svg"));
      svg.setAttribute("width", String(side));
      svg.setAttribute("height", String(side));
      if (!share) return;
      // The background fills the square, and the drawing, in a group of its own, is shrunk
      // around its middle and moved to the middle of the square.
      const background = /** @type {SVGRectElement} */ (svg.querySelector("rect"));
      background.removeAttribute("rx");
      const drawing = document.createElementNS("http://www.w3.org/2000/svg", "g");
      for (const node of [...svg.children]) if (node !== background) drawing.appendChild(node);
      svg.appendChild(drawing);
      const box = drawing.getBBox();
      const { width, height } = svg.viewBox.baseVal;
      const x = width / 2 - share * (box.x + box.width / 2);
      const y = height / 2 - share * (box.y + box.height / 2);
      drawing.setAttribute("transform", `translate(${x} ${y}) scale(${share})`);
    }, { side: icon.side, share: icon.logo || 0 });
    await page.locator("svg").screenshot({ path: path.join(WEB, icon.file), omitBackground: true });
    console.log(`${icon.file}: ${icon.side}x${icon.side}`);
  }
}

draw().catch((error) => {
  console.error(error);
  process.exit(1);
});
