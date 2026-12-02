import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { cacheDir, ensureDir, bytes } from "./util.js";

export class Cache {
  constructor({ dir = null, enabled = true } = {}) {
    this.root = dir ? path.resolve(dir) : cacheDir();
    this.enabled = enabled;
    this.chunkDir = path.join(this.root, "chunks");
    this.finalDir = path.join(this.root, "finals");
    this.metaDir = path.join(this.root, "meta");
    this.tmpDir = path.join(this.root, "tmp");
    if (this.enabled) {
      for (const d of [this.chunkDir, this.finalDir, this.metaDir, this.tmpDir]) ensureDir(d);
    }
  }

  /** Run journals and the compiled native runner are not synthesis cache. */
  owns(file) {
    const rel = path.relative(this.root, file);
    return !rel.startsWith("runs" + path.sep) && !rel.startsWith("bin" + path.sep);
  }

  shard(key) {
    return [key.slice(0, 2), key];
  }

  chunkPath(key) {
    const [a, b] = this.shard(key);
    return path.join(this.chunkDir, a, `${b}.wav`);
  }

  getChunk(key) {
    if (!this.enabled) return null;
    const file = this.chunkPath(key);
    try {
      const st = fs.statSync(file);
      return st.size > 44 ? file : null;
    } catch {
      return null;
    }
  }

  putChunk(key, sourceFile) {
    if (!this.enabled) return;
    const dest = this.chunkPath(key);
    this.copyAtomic(sourceFile, dest);
  }

  finalPath(key, ext) {
    const [a, b] = this.shard(key);
    return path.join(this.finalDir, a, `${b}.${ext}`);
  }

  metaPath(key) {
    const [a, b] = this.shard(key);
    return path.join(this.metaDir, a, `${b}.json`);
  }

  getFinal(key, ext) {
    if (!this.enabled) return null;
    const file = this.finalPath(key, ext);
    try {
      if (fs.statSync(file).size <= 0) return null;
      const metaFile = this.metaPath(key);
      const meta = JSON.parse(fs.readFileSync(metaFile, "utf8"));
      return { file, meta };
    } catch {
      return null;
    }
  }

  putFinal(key, sourceFile, meta, ext) {
    if (!this.enabled) return;
    this.copyAtomic(sourceFile, this.finalPath(key, ext));
    this.writeAtomic(this.metaPath(key), JSON.stringify(meta));
  }

  copyAtomic(source, dest) {
    ensureDir(path.dirname(dest));
    const tmp = path.join(path.dirname(dest), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
    fs.copyFileSync(source, tmp);
    fs.renameSync(tmp, dest);
  }

  writeAtomic(dest, data) {
    ensureDir(path.dirname(dest));
    const tmp = path.join(path.dirname(dest), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
    fs.writeFileSync(tmp, data);
    fs.renameSync(tmp, dest);
  }

  stats() {
    const entries = [];
    const walk = (dir) => {
      let list = [];
      try {
        list = fs.readdirSync(dir, { withFileTypes: true });
      } catch {
        return;
      }
      for (const e of list) {
        const p = path.join(dir, e.name);
        if (e.isDirectory()) {
          if (dir === this.root && (e.name === "runs" || e.name === "bin")) continue;
          walk(p);
        } else if (e.isFile() && this.owns(p)) {
          try {
            const st = fs.statSync(p);
            entries.push({ path: p, bytes: st.size, mtime: st.mtimeMs });
          } catch {
            /* ignore */
          }
        }
      }
    };
    walk(this.root);
    const total = entries.reduce((a, b) => a + b.bytes, 0);
    return {
      dir: this.root,
      files: entries.length,
      bytes: total,
      human: bytes(total),
      chunks: entries.filter((e) => e.path.includes(`${path.sep}chunks${path.sep}`)).length,
      finals: entries.filter((e) => e.path.includes(`${path.sep}finals${path.sep}`)).length,
    };
  }

  clear() {
    const before = this.stats();
    for (const d of [this.chunkDir, this.finalDir, this.metaDir, this.tmpDir]) {
      try {
        fs.rmSync(d, { recursive: true, force: true });
      } catch {
        /* ignore */
      }
    }
    for (const d of [this.chunkDir, this.finalDir, this.metaDir, this.tmpDir]) ensureDir(d);
    return before;
  }

  prune(maxBytes) {
    const entries = [];
    const walk = (dir) => {
      let list = [];
      try {
        list = fs.readdirSync(dir, { withFileTypes: true });
      } catch {
        return;
      }
      for (const e of list) {
        if (e.isDirectory()) {
          const p = path.join(dir, e.name);
          if (dir === this.root && (e.name === "runs" || e.name === "bin")) continue;
          walk(p);
        } else if (e.isFile() && this.owns(path.join(dir, e.name))) {
          try {
            const st = fs.statSync(path.join(dir, e.name));
            entries.push({ path: path.join(dir, e.name), bytes: st.size, mtime: st.mtimeMs });
          } catch {
            /* ignore */
          }
        }
      }
    };
    walk(this.root);
    entries.sort((a, b) => a.mtime - b.mtime);
    let total = entries.reduce((a, b) => a + b.bytes, 0);
    let removed = 0;
    const used = total;
    while (total > maxBytes && entries.length) {
      const e = entries.shift();
      try {
        fs.unlinkSync(e.path);
        total -= e.bytes;
        removed++;
      } catch {
        /* ignore */
      }
    }
    return { used, remaining: total, removed, human: bytes(total) };
  }
}
