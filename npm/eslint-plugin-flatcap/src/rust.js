import fs from "node:fs";
import path from "node:path";
import { parse } from "smol-toml";
import { inside, segments, isObject } from "./workspace.js";

const skipWalkDirs = new Set([
  "node_modules",
  "dist",
  "build",
  "coverage",
  "+",
  "@assets",
  "generated",
]);
const forbiddenPackageDirs = new Set(["tests", "benches", "examples", "crates"]);
const dependencyTableKeys = new Set(["dependencies", "dev-dependencies", "build-dependencies"]);

export function normalizeCrateLibName(name) {
  return String(name).replace(/-/g, "_");
}

export function defaultLibName(crateName) {
  return normalizeCrateLibName(crateName);
}

export function packagePathKey(env, dir) {
  return segments(path.relative(env.packages, dir)).join("/");
}

export function expectedCrateName(env, dir) {
  const prefix = (env.settings.crateOwnerPrefix ?? "").replace(/\\/g, "/").replace(/\/$/, "");
  let parts = segments(path.relative(env.packages, dir)).map((s) => s.replace(/^[+@]/, ""));
  if (prefix) {
    const prefixParts = prefix.split("/").filter(Boolean);
    if (parts.slice(0, prefixParts.length).join("/") === prefixParts.join("/"))
      parts = parts.slice(prefixParts.length);
  }
  return parts.join("-");
}

export function readCargo(file) {
  try {
    const value = parse(fs.readFileSync(file, "utf8"));
    return isObject(value) ? value : null;
  } catch {
    return null;
  }
}

function listDir(dir) {
  try {
    return fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return [];
  }
}

function isSkippedDirName(name) {
  return skipWalkDirs.has(name) || (name.startsWith(".") && name !== ".");
}

function collectDependencyTables(value, out) {
  if (!isObject(value)) return;
  for (const [key, nested] of Object.entries(value)) {
    if (dependencyTableKeys.has(key)) out.push(nested);
    if (key === "target" || key.startsWith("target.")) collectDependencyTables(nested, out);
    else if (isObject(nested)) collectDependencyTables(nested, out);
  }
}

export function cargoDependencyTables(cargo) {
  const tables = [];
  if (!cargo) return tables;
  collectDependencyTables(cargo, tables);
  return tables;
}

function dependencyEntries(table) {
  if (!isObject(table)) return [];
  return Object.entries(table);
}

function crateRestriction(env, importerDir, crateName, crateToInfo) {
  const lib = normalizeCrateLibName(crateName);
  const target = crateToInfo.index.get(lib);
  if (!target?.name) return null;
  const scope = env.scope.replace(/\/$/, "");
  const parts = target.name.slice(target.name.indexOf("/") + 1).split(".");
  for (let index = 0; index < parts.length; index++) {
    if (!parts[index].startsWith("_")) continue;
    const parent = `${scope}/${parts.slice(0, index).join(".")}`;
    const restrictedTree = `${scope}/${parts.slice(0, index + 1).join(".")}`;
    const privatePackage = parts[index].startsWith("__");
    const importerName = env.info(importerDir).name;
    const ownsTargetInsidePrivateTree =
      importerName?.startsWith(`${restrictedTree}.`) && target.name.startsWith(`${importerName}.`);
    const allowed = privatePackage
      ? importerName === parent ||
        importerName === restrictedTree ||
        ownsTargetInsidePrivateTree
      : importerName === parent || importerName?.startsWith(`${parent}.`);
    const detached =
      inside(env.packages, importerDir) &&
      segments(path.relative(env.packages, importerDir)).some((s) => s.startsWith("+"));
    if (detached || !allowed) {
      return privatePackage
        ? `rust dependency ${crateName} is private to ${parent}`
        : `rust dependency ${crateName} is protected to ${parent} and its descendants`;
    }
  }
  return null;
}

function declaredTestBenchPaths(cargo) {
  const paths = new Set();
  for (const key of ["test", "bench"]) {
    const entries = cargo[key];
    if (!entries) continue;
    const list = Array.isArray(entries) ? entries : [entries];
    for (const entry of list) {
      if (isObject(entry) && typeof entry.path === "string") paths.add(entry.path.replace(/\\/g, "/"));
    }
  }
  return paths;
}

function scanSrcRust(dir, pathKey, allowSubfolders, problems) {
  const src = path.join(dir, "src");
  if (!fs.existsSync(src)) {
    problems.push("rust package must have a flat src/ directory");
    return;
  }
  let flat = true;
  for (const entry of listDir(src)) {
    if (entry.isDirectory()) {
      flat = false;
      if (!allowSubfolders)
        problems.push(`rust src/ must be flat; remove subdirectory ${path.posix.join("src", entry.name)}`);
    } else if (!entry.name.endsWith(".rs") && entry.name !== ".gitkeep")
      problems.push(`rust src/ may only contain .rs files; remove ${path.posix.join("src", entry.name)}`);
  }
  if (allowSubfolders && flat)
    problems.push(
      `remove ${pathKey} from allowRustSrcSubfolders; src/ is already flat`,
    );
}

export function rustPackageProblems(env, info, crateToInfo) {
  const problems = [];
  const cargoPath = path.join(info.dir, "Cargo.toml");
  if (!fs.existsSync(cargoPath)) return problems;
  const cargo = readCargo(cargoPath);
  const cargoRel = path.relative(env.root, cargoPath).replace(/\\/g, "/");
  if (!cargo) {
    problems.push(`${cargoRel}: invalid Cargo.toml`);
    return problems;
  }
  if (!cargo.package) {
    problems.push(`${cargoRel}: package Cargo.toml must declare [package]`);
    return problems;
  }
  const pathKey = packagePathKey(env, info.dir);
  const expectedName = expectedCrateName(env, info.dir);
  if (cargo.package.name !== expectedName)
    problems.push(
      `${cargoRel}: [package] name must be ${expectedName} (crateOwnerPrefix applies to the path)`,
    );
  if (isObject(cargo.lib) && cargo.lib.name !== undefined) {
    const libName = cargo.lib.name;
    if (libName !== defaultLibName(cargo.package?.name ?? expectedName))
      problems.push(`${cargoRel}: [lib] name must not differ from the default library name`);
  }
  const libKey = normalizeCrateLibName(cargo.package.name ?? expectedName);
  const others = crateToInfo.collisions.get(libKey);
  if (others?.length > 1) {
    for (const other of others) {
      if (other.dir === info.dir) continue;
      problems.push(
        `${cargoRel}: crate library name collides with ${path.relative(env.root, path.join(other.dir, "Cargo.toml")).replace(/\\/g, "/")}`,
      );
    }
  }

  const allowSubfolders = (env.settings.allowRustSrcSubfolders ?? []).includes(pathKey);
  scanSrcRust(info.dir, pathKey, allowSubfolders, problems);

  if (fs.existsSync(path.join(info.dir, "build.rs")) && !fs.statSync(path.join(info.dir, "build.rs")).isFile())
    problems.push("build.rs must be a file beside Cargo.toml");

  for (const name of forbiddenPackageDirs) {
    const forbidden = path.join(info.dir, name);
    if (fs.existsSync(forbidden))
      problems.push(`remove forbidden Rust layout directory ${name}/ from the package`);
  }

  const testsDir = path.join(info.dir, "__tests__");
  const declared = declaredTestBenchPaths(cargo);
  if (fs.existsSync(testsDir)) {
    for (const entry of listDir(testsDir)) {
      if (entry.isDirectory()) continue;
      if (!entry.name.endsWith(".rs")) continue;
      const rel = `__tests__/${entry.name}`;
      if (!declared.has(rel))
        problems.push(`${cargoRel}: declare [[test]] or [[bench]] with path = "${rel}"`);
    }
    for (const rel of declared) {
      if (!rel.startsWith("__tests__/")) {
        problems.push(`${cargoRel}: Rust integration tests and benches must live under __tests__/ (${rel})`);
        continue;
      }
      const file = path.join(info.dir, rel);
      if (!fileExists(file)) problems.push(`${cargoRel}: declared Rust path does not exist: ${rel}`);
    }
  } else {
    for (const rel of declared)
      if (rel.startsWith("__tests__/"))
        problems.push(`${cargoRel}: declared Rust path does not exist: ${rel}`);
  }

  for (const table of cargoDependencyTables(cargo)) {
    for (const [depName, spec] of dependencyEntries(table)) {
      if (typeof spec === "string") continue;
      if (!isObject(spec)) continue;
      if (spec.path !== undefined)
        problems.push(
          `${cargoRel}: dependency ${depName} must use ${depName}.workspace = true, not path`,
        );
      if (spec.workspace === true) {
        const violation = crateRestriction(env, info.dir, depName, crateToInfo);
        if (violation) problems.push(`${cargoRel}: ${violation}`);
        if (!crateToInfo.index.has(normalizeCrateLibName(depName)))
          problems.push(`${cargoRel}: workspace dependency ${depName} is not a workspace crate`);
      }
    }
  }

  return problems;
}

function fileExists(file) {
  try {
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}

export function walkStrayPackageCargo(env) {
  const problems = [];
  function visit(dir) {
    for (const entry of listDir(dir)) {
      if (!entry.isDirectory() || isSkippedDirName(entry.name)) continue;
      visit(path.join(dir, entry.name));
    }
    const cargoPath = path.join(dir, "Cargo.toml");
    if (!fs.existsSync(cargoPath)) return;
    const cargo = readCargo(cargoPath);
    if (!cargo?.package) return;
    const manifest = path.join(dir, "package.json");
    if (!fs.existsSync(manifest)) {
      problems.push(
        `${path.relative(env.root, cargoPath).replace(/\\/g, "/")}: Cargo.toml with [package] must sit beside package.json`,
      );
    }
  }
  visit(env.packages);
  return problems;
}

export function rustWorkspaceProblems(env, rustPackages) {
  const problems = [];
  const rootCargoPath = path.join(env.root, "Cargo.toml");
  if (!rustPackages.length) return problems;
  const rootCargo = readCargo(rootCargoPath);
  if (!rootCargo?.workspace) {
    problems.push("Cargo.toml: add [workspace] listing every Rust package");
    return problems;
  }
  const members = new Set(
    (Array.isArray(rootCargo.workspace.members)
      ? rootCargo.workspace.members
      : typeof rootCargo.workspace.members === "string"
        ? [rootCargo.workspace.members]
        : []
    ).map((m) => m.replace(/\\/g, "/")),
  );
  const deps = isObject(rootCargo.workspace.dependencies) ? rootCargo.workspace.dependencies : {};
  for (const info of rustPackages) {
    const member = path.relative(env.root, info.dir).replace(/\\/g, "/");
    if (!members.has(member))
      problems.push(`Cargo.toml: [workspace].members must include ${member}`);
    const crateName = expectedCrateName(env, info.dir);
    const entry = deps[crateName];
    if (!isObject(entry) || typeof entry.path !== "string")
      problems.push(
        `Cargo.toml: [workspace.dependencies].${crateName} must exist with path = "${member}"`,
      );
    else if (entry.path.replace(/\\/g, "/") !== member)
      problems.push(
        `Cargo.toml: [workspace.dependencies].${crateName}.path must be "${member}"`,
      );
  }
  for (const name of Object.keys(deps)) {
    const lib = normalizeCrateLibName(name);
    const pkg = rustPackages.find((p) => normalizeCrateLibName(expectedCrateName(env, p.dir)) === lib);
    if (!pkg)
      problems.push(`Cargo.toml: [workspace.dependencies].${name} does not match a Rust package`);
  }
  return problems;
}

export function buildCrateIndex(env, packages) {
  const index = new Map();
  const collisions = new Map();
  for (const info of packages) {
    const cargoPath = path.join(info.dir, "Cargo.toml");
    if (!fs.existsSync(cargoPath)) continue;
    const cargo = readCargo(cargoPath);
    if (!cargo?.package) continue;
    const name = cargo.package.name ?? expectedCrateName(env, info.dir);
    const lib = normalizeCrateLibName(name);
    const entry = { ...info, crateName: name };
    index.set(lib, entry);
    if (!collisions.has(lib)) collisions.set(lib, []);
    collisions.get(lib).push(entry);
  }
  return { index, collisions };
}

export function rustManifestProblems(env, info, crateToInfo) {
  return rustPackageProblems(env, info, crateToInfo);
}

export function hasPackageCargo(dir) {
  try {
    return fs.statSync(path.join(dir, "Cargo.toml")).isFile();
  } catch {
    return false;
  }
}