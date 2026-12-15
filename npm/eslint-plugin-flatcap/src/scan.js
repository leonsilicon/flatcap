import fs from "node:fs";
import path from "node:path";
import { readManifest } from "./workspace.js";
import {
  buildCrateIndex,
  buildRootWorkspaceCatalog,
  hasPackageCargo,
  rustWorkspaceProblems,
  walkStrayPackageCargo,
} from "./rust.js";

// Whole-workspace facts (the package walk, every manifest, the crate index, the stray-Cargo walk) take
// hundreds of milliseconds to collect in a large repository, so files share one scan instead of
// repeating it. Neither Oxlint nor ESLint tells a plugin when a run starts or ends, so the scan cannot
// be tied to a run; it is tied to the file system instead. Every path the scan read is recorded with
// its stat signature (a directory's mtime covers entries added, removed or renamed), and the scan is
// reused only while all of them are unchanged. No clock is involved: an edit is seen by the next
// check, never hidden by a cache that has merely not expired.
// Checking thousands of paths for each of thousands of files would cost nearly as much as the scan, so
// one check is trusted for the rest of the lint turn (see lintTurn in workspace.js).
export const stats = { collects: 0, checks: 0 };
const snapshots = new Map();
// walkStrayPackageCargo (rust.js) enters the @-prefixed directories the package walk skips, except
// @assets, so the paths it reads there are recorded too.
const strayHidden = (name) =>
  ["node_modules", "dist", "build", "coverage", "+", "@assets", "generated"].includes(name) ||
  (name.startsWith(".") && name !== ".");
const skipped = (name) =>
  ["node_modules", "dist", "build", "coverage", "+", "generated"].includes(name) ||
  /^[.@]/.test(name);
const signature = (stat) =>
  stat ? `${stat.mtimeMs}|${stat.ctimeMs}|${stat.size}|${stat.ino}` : null;
const stat = (file) => {
  try {
    return fs.statSync(file, { throwIfNoEntry: false });
  } catch {
    return undefined;
  }
};

function collect(env) {
  stats.collects++;
  // Signatures are taken before the reads, so an edit racing the scan fails the next check instead of
  // hiding behind a fresh signature. A missing path is recorded as absent.
  const inputs = new Map();
  const record = (file) => {
    if (!inputs.has(file)) inputs.set(file, signature(stat(file)));
  };
  const packages = [];
  function visit(dir) {
    record(dir);
    // A package.json appearing or vanishing changes its directory, which is already recorded.
    const manifestPath = path.join(dir, "package.json");
    if (stat(manifestPath)) {
      record(manifestPath);
      const manifest = readManifest(dir);
      packages.push({ dir, manifest, name: manifest?.name ?? null });
    }
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const file = path.join(dir, entry.name);
      // The crate index reads every Cargo.toml the walk passes.
      if (entry.name === "Cargo.toml") record(file);
      // Do not traverse symlinks, generated output, fixtures, or package asset trees.
      if (entry.isDirectory() && !skipped(entry.name)) visit(file);
      else if (entry.isDirectory() && entry.name.startsWith("@") && !strayHidden(entry.name))
        visitStray(file);
    }
  }
  function visitStray(dir) {
    record(dir);
    for (const name of ["Cargo.toml", "package.json"]) if (stat(path.join(dir, name))) record(path.join(dir, name));
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries)
      if (entry.isDirectory() && !strayHidden(entry.name)) visitStray(path.join(dir, entry.name));
  }
  visit(env.packages);
  record(path.join(env.root, "Cargo.toml"));
  const rootCatalog = buildRootWorkspaceCatalog(env);
  // A workspace crate's path may lie in a tree the walk skips.
  for (const entry of rootCatalog.workspaceCrates)
    for (const name of ["Cargo.toml", "package.json"]) record(path.join(entry.packageDir, name));
  const rustPackages = packages.filter((info) => hasPackageCargo(info.dir));
  return {
    inputs,
    packages,
    rootCatalog,
    crateCatalog: buildCrateIndex(env, packages),
    workspaceProblems: rustWorkspaceProblems(env, rustPackages, rootCatalog),
    strayProblems: walkStrayPackageCargo(env),
  };
}

function unchanged(snapshot) {
  stats.checks++;
  for (const [file, sig] of snapshot.inputs) if (signature(stat(file)) !== sig) return false;
  return true;
}

// Shared workspace facts for one file.
export function scan(env) {
  const key = JSON.stringify([env.root, env.packages, env.settings]);
  let snapshot = snapshots.get(key);
  if (snapshot && env.turn.trustedScans.has(snapshot)) return snapshot;
  if (!snapshot || !unchanged(snapshot)) snapshots.set(key, (snapshot = collect(env)));
  env.turn.trustedScans.add(snapshot);
  return snapshot;
}
