import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

const skippedDirectories = new Set(["node_modules", "dist", "build", "coverage"]);
const posix = (file) => file.split(path.sep).join("/");

function realpath(file) {
  try {
    return fs.realpathSync(file);
  } catch {
    return path.resolve(file);
  }
}

/**
 * Tracked files below `directories` (relative to env.root), as root-relative POSIX paths.
 * Uses `git ls-files --cached` when env.root is itself a Git repository root, and otherwise
 * walks the filesystem, skipping node_modules, build output, and dot entries.
 */
export function repositoryFiles(env, directories) {
  const existing = [...new Set(directories)].filter((dir) =>
    fs.existsSync(path.join(env.root, dir)),
  );
  if (!existing.length) return [];
  const toplevel = spawnSync("git", ["rev-parse", "--show-toplevel"], {
    cwd: env.root,
    encoding: "utf8",
  });
  if (toplevel.status === 0 && realpath(toplevel.stdout.trim()) === realpath(env.root)) {
    const listed = spawnSync("git", ["ls-files", "-z", "--cached", "--", ...existing], {
      cwd: env.root,
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
    });
    if (listed.status === 0)
      return listed.stdout
        .split("\0")
        .filter(Boolean)
        .filter((file) => {
          try {
            return fs.statSync(path.join(env.root, file)).isFile();
          } catch {
            return false; // deleted but still indexed, or a submodule gitlink directory
          }
        });
  }
  const result = [];
  function visit(dir) {
    let entries;
    try {
      entries = fs.readdirSync(path.join(env.root, dir), { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (entry.name.startsWith(".") || skippedDirectories.has(entry.name)) continue;
      const relative = `${dir}/${entry.name}`;
      if (entry.isDirectory()) visit(relative);
      else if (entry.isFile()) result.push(relative);
    }
  }
  for (const dir of existing) visit(posix(path.normalize(dir)).replace(/\/$/, ""));
  return result;
}

const stringList = (value, fallback) =>
  Array.isArray(value) && value.every((item) => typeof item === "string") ? value : fallback;
const trimSlashes = (value) => value.replace(/^(?:\.\/)+/, "").replace(/\/+$/, "");

/** Roots (relative to env.root) whose component folders must hold subpackages. */
export function componentRoots(env) {
  const roots = stringList(env.settings.componentRoots, [
    posix(path.relative(env.root, env.packages)) || ".",
  ]);
  return roots.map(trimSlashes);
}
export const componentFolders = (env) =>
  stringList(env.settings.componentFolders, ["components", "_components"]);
export const allowedUnpackaged = (env) =>
  stringList(env.settings.allowUnpackagedPaths, []).map(trimSlashes);

/** True when `relative` equals `prefix` or lies below it (POSIX, root-relative). */
export const underPrefix = (relative, prefix) =>
  prefix === "" || prefix === "." || relative === prefix || relative.startsWith(`${prefix}/`);

/**
 * Classifies a root-relative POSIX path in a component folder (a `components/` or `_components/`
 * directory below a component root): "group" for a package.json that makes the folder itself a
 * package, "source" for a TypeScript file outside any package below the folder, else null.
 */
export function componentProblem(env, relative) {
  if (/(?:^|\/)(?:@[^/]+|__tests__)\//.test(relative)) return null;
  if (!componentRoots(env).some((root) => underPrefix(relative, root))) return null;
  const parts = relative.split("/");
  const folders = componentFolders(env);
  const group = parts.findLastIndex(
    (part, index) => index < parts.length - 1 && folders.includes(part),
  );
  if (group === -1) return null;
  if (parts.at(-1) === "package.json" && group === parts.length - 2) return "group";
  if (!/\.tsx?$/.test(relative)) return null;
  for (let end = parts.length - 1; end > group + 1; end--)
    if (fs.existsSync(path.join(env.root, ...parts.slice(0, end), "package.json"))) return null;
  return "source";
}

/** Root-relative paths under packagesDir that no package.json owns. */
export function unpackagedFiles(env) {
  const packagesDir = posix(path.relative(env.root, env.packages));
  if (!packagesDir || packagesDir.startsWith("..") || path.isAbsolute(packagesDir)) return [];
  const allowed = allowedUnpackaged(env);
  const owners = new Map();
  const owned = (directory) => {
    if (directory === packagesDir || !underPrefix(directory, packagesDir)) return false;
    if (!owners.has(directory))
      owners.set(
        directory,
        fs.existsSync(path.join(env.root, directory, "package.json")) ||
          owned(path.posix.dirname(directory)),
      );
    return owners.get(directory);
  };
  return repositoryFiles(env, [packagesDir]).filter(
    (file) => !owned(path.posix.dirname(file)) && !allowed.some((prefix) => underPrefix(file, prefix)),
  );
}
