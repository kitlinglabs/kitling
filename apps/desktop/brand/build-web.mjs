import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// Website exports (favicons, touch icon, social cards) from the brand masters in this folder.
// Requires `rsvg-convert` (Homebrew librsvg). Run build-favicon.mjs afterwards for favicon.ico.
const brand = (name) => fileURLToPath(new URL(`./${name}`, import.meta.url));
const webDirectory = fileURLToPath(new URL("./web/", import.meta.url));

const render = (svgPath, outputPath, width, height = width) =>
  execFileSync("rsvg-convert", ["-w", `${width}`, "-h", `${height}`, svgPath, "-o", outputPath]);

const appIcon = await readFile(brand("kitling-app-icon.svg"), "utf8");
const avatar = (await readFile(brand("kitling-avatar.png"))).toString("base64");
const wordmarkPath = (source) => source.match(/<g fill="[^"]+">([\s\S]*)<\/g><\/svg>/)?.[1];
const wordmarks = {
  light: wordmarkPath(await readFile(brand("kitling-wordmark-light.svg"), "utf8")),
  dark: wordmarkPath(await readFile(brand("kitling-wordmark-dark.svg"), "utf8")),
};
if (!appIcon.includes('viewBox="0 0 1024 1024"') || !wordmarks.light || !wordmarks.dark) {
  throw new Error("A brand master no longer matches the structure this script expects");
}

// Social cards: the seated fox, the wordmark and the tagline on the app's canvas colours.
const socialCards = [
  { name: "light", canvas: "#FBF7F1", wordmark: "#FF641F", text: "#2A1B20" },
  { name: "dark", canvas: "#1A1614", wordmark: "#FFF8ED", text: "#F2EEEA" },
];

const workDirectory = await mkdtemp(join(tmpdir(), "kitling-web-"));
try {
  // Below 64 px the fox head stands in for the seated fox.
  for (const size of [16, 32, 48]) {
    render(brand("kitling-fox-head.svg"), `${webDirectory}favicon-${size}.png`, size);
  }

  // iOS masks the touch icon itself, so crop to the tile instead of keeping transparent corners.
  const touchIcon = join(workDirectory, "touch.svg");
  await writeFile(touchIcon, appIcon.replace('viewBox="0 0 1024 1024"', 'viewBox="84 84 856 856"'));
  render(touchIcon, `${webDirectory}apple-touch-icon.png`, 180);

  for (const { name, canvas, wordmark, text } of socialCards) {
    const card = join(workDirectory, `social-${name}.svg`);
    await writeFile(
      card,
      `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 1200 630">
<rect width="1200" height="630" fill="${canvas}"/>
<g transform="translate(96 230) scale(0.14)" fill="${wordmark}">${wordmarks[name]}</g>
<text x="98" y="420" font-family="Avenir Next" font-weight="500" font-size="44" fill="${text}">Your AI kit, everywhere.</text>
<image x="650" y="90" width="480" height="480" xlink:href="data:image/png;base64,${avatar}"/>
</svg>`,
    );
    render(card, `${webDirectory}kitling-social-${name}.png`, 1200, 630);
  }
} finally {
  await rm(workDirectory, { recursive: true, force: true });
}

console.log(`Wrote favicons, the touch icon and social cards to ${webDirectory}`);
