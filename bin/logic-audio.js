#!/usr/bin/env node
import { main } from "../src/cli.js";
import { emitError } from "../src/output.js";
import { exitCodeFor } from "../src/util.js";

// Piping audio into `head`, `ffplay -x` or a player that exits early closes
// stdout underneath us. That is normal Unix behavior, not an error.
for (const stream of [process.stdout, process.stderr]) {
  stream.on("error", (err) => {
    if (err.code === "EPIPE") process.exit(0);
    throw err;
  });
}

main(process.argv.slice(2)).catch((err) => {
  const command = err?.command || process.argv[2] || "unknown";
  emitError(command, err);
  if (process.env.LOGIC_AUDIO_DEBUG) process.stderr.write(`\n${err?.stack}\n`);
  process.exit(exitCodeFor(err));
});
