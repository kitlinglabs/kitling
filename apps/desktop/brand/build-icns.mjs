import { readFile, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const brandDirectory = fileURLToPath(new URL("./", import.meta.url));
const iconsetDirectory = fileURLToPath(
  new URL("../macos/Kitling.iconset/", import.meta.url),
);
const outputPath = fileURLToPath(
  new URL("../macos/icon.icns", import.meta.url),
);

const representations = [
  ["icp4", "icon_16x16.png"],
  ["icp5", "icon_32x32.png"],
  ["icp6", "icon_32x32@2x.png"],
  ["ic07", "icon_128x128.png"],
  ["ic08", "icon_256x256.png"],
  ["ic09", "icon_512x512.png"],
  ["ic10", "icon_512x512@2x.png"],
];

const pngSignature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

function chunk(type, data) {
  const header = Buffer.alloc(8);
  header.write(type, 0, 4, "ascii");
  header.writeUInt32BE(data.length + header.length, 4);
  return Buffer.concat([header, data]);
}

const chunks = [];
for (const [type, filename] of representations) {
  const data = await readFile(`${iconsetDirectory}${filename}`);
  if (!data.subarray(0, pngSignature.length).equals(pngSignature)) {
    throw new Error(`${filename} is not a PNG`);
  }
  chunks.push(chunk(type, data));
}

const body = Buffer.concat(chunks);
const header = Buffer.alloc(8);
header.write("icns", 0, 4, "ascii");
header.writeUInt32BE(body.length + header.length, 4);

await writeFile(outputPath, Buffer.concat([header, body]));
console.log(`Wrote ${outputPath} from ${representations.length} PNG representations.`);
console.log(`Brand source: ${brandDirectory}kitling-app-icon.svg`);
