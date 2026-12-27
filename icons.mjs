import sharp from "sharp";
import { mkdirSync, writeFileSync } from "node:fs";
const dir = "src-tauri/icons/";
mkdirSync(dir, { recursive: true });
const sizes = [16, 32, 48, 64, 128, 256],
  header = Buffer.alloc(6 + 16 * sizes.length),
  parts = [header];
header.writeUInt16LE(1, 2);
header.writeUInt16LE(sizes.length, 4);
let offset = header.length;
const source = await sharp(process.argv[2])
  .extract({ left: 409, top: 401, width: 1230, height: 1245 })
  .resize(1024, 1024, { fit: "fill" })
  .composite([
    {
      input: Buffer.from(
        '<svg width="1024" height="1024"><rect width="1024" height="1024" rx="228" fill="white"/></svg>',
      ),
      blend: "dest-in",
    },
  ])
  .png()
  .toBuffer();
for (const [i, n] of sizes.entries()) {
  const data = await sharp(source).resize(n).png().toBuffer();
  writeFileSync(dir + n + ".png", data);
  const p = 6 + 16 * i;
  header[p] = header[p + 1] = n % 256;
  header.writeUInt16LE(1, p + 4);
  header.writeUInt16LE(32, p + 6);
  header.writeUInt32LE(data.length, p + 8);
  header.writeUInt32LE(offset, p + 12);
  offset += data.length;
  parts.push(data);
}
writeFileSync(dir + "vrm.ico", Buffer.concat(parts));
