"use strict";

const fs = require("fs");
const https = require("https");
const path = require("path");
const { execFileSync } = require("child_process");
const pkg = require("../package.json");

const REPO = process.env.REMCARDS_RELEASE_REPO || "GekkoQuest/remcards";

function resolveTarget() {
  const key = `${process.platform}-${process.arch}`;
  const map = {
    "win32-x64": { target: "x86_64-pc-windows-msvc", ext: "zip", bin: "remcards.exe" },
    "darwin-arm64": { target: "aarch64-apple-darwin", ext: "tar.gz", bin: "remcards" },
    "darwin-x64": { target: "x86_64-apple-darwin", ext: "tar.gz", bin: "remcards" },
    "linux-x64": { target: "x86_64-unknown-linux-gnu", ext: "tar.gz", bin: "remcards" },
  };
  return map[key] || null;
}

function download(url, dest) {
  return new Promise((resolve, reject) => {
    https
      .get(url, { headers: { "User-Agent": "remcards-npm-installer" } }, (res) => {
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
          return resolve(download(res.headers.location, dest));
        }
        if (res.statusCode !== 200) {
          return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
        }
        const out = fs.createWriteStream(dest);
        res.pipe(out);
        out.on("finish", () => out.close(resolve));
        out.on("error", reject);
      })
      .on("error", reject);
  });
}

async function main() {
  if (process.env.REMCARDS_SKIP_DOWNLOAD === "1") return;
  const info = resolveTarget();
  if (!info) {
    console.warn(`remcards: no prebuilt binary for ${process.platform}-${process.arch}; build from source with Cargo.`);
    return;
  }

  const nativeDir = path.join(__dirname, "..", "native");
  fs.mkdirSync(nativeDir, { recursive: true });
  const archiveName = `remcards-v${pkg.version}-${info.target}.${info.ext}`;
  const archivePath = path.join(nativeDir, archiveName);
  const url = `https://github.com/${REPO}/releases/download/v${pkg.version}/${archiveName}`;

  try {
    await download(url, archivePath);
    if (info.ext === "zip") {
      execFileSync("powershell", [
        "-NoProfile",
        "-Command",
        `Expand-Archive -Force -Path '${archivePath}' -DestinationPath '${nativeDir}'`,
      ]);
    } else {
      execFileSync("tar", ["-xzf", archivePath, "-C", nativeDir]);
      fs.chmodSync(path.join(nativeDir, info.bin), 0o755);
    }
    fs.unlinkSync(archivePath);
  } catch (err) {
    console.warn(`remcards: could not fetch prebuilt binary (${err.message}). Build locally with \`cargo build --release\`.`);
  }
}

main();
