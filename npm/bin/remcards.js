#!/usr/bin/env node
"use strict";

const { spawnSync } = require("child_process");
const fs = require("fs");
const path = require("path");

const exe = process.platform === "win32" ? "remcards.exe" : "remcards";
const binPath = path.join(__dirname, "..", "native", exe);

if (!fs.existsSync(binPath)) {
  console.error(
    `remcards native binary not found at ${binPath}.\n` +
      `Re-run \`npm rebuild remcards\` or install via Cargo: \`cargo install --git https://github.com/GekkoQuest/remcards\`.`
  );
  process.exit(1);
}

const res = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
if (res.error) {
  console.error(res.error.message);
  process.exit(1);
}
process.exit(res.status ?? 0);
