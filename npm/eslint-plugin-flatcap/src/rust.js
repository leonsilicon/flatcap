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

export function crateNameSeparator(env) {
  return env.settings.crateNameSeparator === "_" ? "_" : "-";
}

export function expectedCrateName(env, dir) {
  const prefix = (env.settings.crateOwnerPrefix ?? "").replace(/\\/g, "/").replace(/\/$/, "");
  let parts = segments(path.relative(env.packages, dir)).map((s) => s.replace(/^[+@]/, ""));
  if (prefix) {
    const prefixParts = prefix.split("/").filter(Boolean);
    if (parts.slice(0, prefixParts.length).join("/") === prefixParts.join("/"))
      parts = parts.slice(prefixParts.length);
  }
  return parts.join(crateNameSeparator(env));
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

function relativeFromRoot(env, targetPath) {
  return path.relative(env.root, targetPath).replace(/\\/g, "/");
}

export function classifyWorkspaceDependency(env, key, spec) {
  if (typeof spec === "string") return { kind: "catalog", key };
  if (!isObject(spec)) return { kind: "catalog", key };
  if (typeof spec.path !== "string") return { kind: "catalog", key };
  const packageDir = path.resolve(env.root, spec.path);
  const relPath = relativeFromRoot(env, packageDir);
  if (!inside(env.packages, packageDir)) return { kind: "external-path", key, path: relPath };
  const expectedName = expectedCrateName(env, packageDir);
  const packageRename = typeof spec.package === "string" ? spec.package : undefined;
  const crateName = packageRename ?? key;
  return {
    kind: "workspace-crate",
    key,
    path: relPath,
    packageDir,
    expectedName,
    crateName,
    packageRename,
  };
}

export function buildRootWorkspaceCatalog(env) {
  const rootCargo = readCargo(path.join(env.root, "Cargo.toml"));
  const table = isObject(rootCargo?.workspace?.dependencies)
    ? rootCargo.workspace.dependencies
    : {};
  const keys = new Set(Object.keys(table));
  const entries = new Map();
  const workspaceCrates = [];
  for (const [key, spec] of Object.entries(table)) {
    const entry = classifyWorkspaceDependency(env, key, spec);
    entries.set(key, entry);
    if (entry.kind === "workspace-crate") workspaceCrates.push(entry);
  }
  return { keys, entries, workspaceCrates };
}

function isRustFlatcapPackage(dir) {
  return (
    fs.existsSync(path.join(dir, "Cargo.toml")) && fs.existsSync(path.join(dir, "package.json"))
  );
}

function normalizeManifestPath(value) {
  return String(value)
    .replace(/\\/g, "/")
    .replace(/^(\.\/)+/, "")
    .replace(/\/+$/, "");
}

function workspacePathList(value) {
  if (Array.isArray(value)) return value.filter((entry) => typeof entry === "string");
  return typeof value === "string" ? [value] : [];
}

function rootWorkspaceExcludes(env) {
  const rootCargo = readCargo(path.join(env.root, "Cargo.toml"));
  return new Set(workspacePathList(rootCargo?.workspace?.exclude).map(normalizeManifestPath));
}

// A standalone workspace owns its own `[workspace]` table and is listed in the root `[workspace].exclude`.
function packageStandaloneState(env, dir, cargo) {
  const member = relativeFromRoot(env, dir);
  return {
    member,
    hasWorkspace: isObject(cargo?.workspace),
    excluded: rootWorkspaceExcludes(env).has(member),
  };
}

export function isStandaloneWorkspacePackage(env, dir, cargo = readCargo(path.join(dir, "Cargo.toml"))) {
  const state = packageStandaloneState(env, dir, cargo);
  return state.hasWorkspace && state.excluded;
}

function workspaceEntryForMember(rootCatalog, memberPath) {
  return rootCatalog.workspaceCrates.find((entry) => entry.path === memberPath) ?? null;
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

export function rustPackageProblems(env, info, crateToInfo, rootCatalog) {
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

  const standalone = isStandaloneWorkspacePackage(env, info.dir, cargo);
  for (const table of cargoDependencyTables(cargo)) {
    for (const [depName, spec] of dependencyEntries(table)) {
      if (typeof spec === "string") continue;
      if (!isObject(spec)) continue;
      if (spec.path !== undefined) {
        problems.push(
          `${cargoRel}: dependency ${depName} must use ${depName}.workspace = true, not path`,
        );
        continue;
      }
      if (spec.workspace !== true) continue;
      if (standalone) {
        const ownDeps = isObject(cargo.workspace?.dependencies) ? cargo.workspace.dependencies : {};
        if (!Object.hasOwn(ownDeps, depName))
          problems.push(
            `${cargoRel}: workspace dependency ${depName} is missing from this standalone workspace's own [workspace.dependencies]`,
          );
        continue;
      }
      if (!rootCatalog.keys.has(depName)) {
        problems.push(
          `${cargoRel}: workspace dependency ${depName} is missing from root [workspace.dependencies]`,
        );
        continue;
      }
      const rootEntry = rootCatalog.entries.get(depName);
      if (rootEntry.kind !== "workspace-crate") continue;
      const violation = crateRestriction(env, info.dir, rootEntry.crateName, crateToInfo);
      if (violation) problems.push(`${cargoRel}: ${violation}`);
      if (!crateToInfo.index.has(normalizeCrateLibName(rootEntry.crateName)))
        problems.push(`${cargoRel}: workspace dependency ${depName} is not a workspace crate`);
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

export function rustWorkspaceProblems(env, rustPackages, rootCatalog) {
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
  const excludes = rootWorkspaceExcludes(env);
  for (const info of rustPackages) {
    const member = relativeFromRoot(env, info.dir);
    const ownCargo = readCargo(path.join(info.dir, "Cargo.toml"));
    const hasWorkspace = isObject(ownCargo?.workspace);
    const excluded = excludes.has(member);
    if (hasWorkspace && excluded) continue;
    if (hasWorkspace) {
      problems.push(
        `Cargo.toml: ${member}/Cargo.toml defines [workspace]; add "${member}" to root [workspace].exclude to keep it a standalone workspace, or remove its [workspace] table and list it in [workspace].members`,
      );
      continue;
    }
    if (excluded) {
      problems.push(
        `Cargo.toml: [workspace].exclude lists ${member} but ${member}/Cargo.toml has no [workspace]; add a [workspace] table to make it a standalone workspace, or remove it from exclude and list it in [workspace].members`,
      );
      continue;
    }
    if (!members.has(member))
      problems.push(`Cargo.toml: [workspace].members must include ${member}`);
    const depEntry = workspaceEntryForMember(rootCatalog, member);
    if (!depEntry)
      problems.push(
        `Cargo.toml: [workspace.dependencies] must include path = "${member}" for the Rust package`,
      );
  }
  for (const entry of rootCatalog.workspaceCrates) {
    if (!isRustFlatcapPackage(entry.packageDir))
      problems.push(
        `Cargo.toml: [workspace.dependencies].${entry.key} must point at a Rust Flatcap package (${entry.path})`,
      );
    const nameOk =
      entry.key === entry.expectedName || entry.packageRename === entry.expectedName;
    if (!nameOk)
      problems.push(
        `Cargo.toml: [workspace.dependencies].${entry.key} crate name must be ${entry.expectedName}`,
      );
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

export function rustManifestProblems(env, info, crateToInfo, rootCatalog) {
  return rustPackageProblems(env, info, crateToInfo, rootCatalog);
}

export function hasPackageCargo(dir) {
  try {
    return fs.statSync(path.join(dir, "Cargo.toml")).isFile();
  } catch {
    return false;
  }
}