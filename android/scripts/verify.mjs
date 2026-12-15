#!/usr/bin/env node
/**
 * Automated verification & regression suite for Seda Android (`seda-android/`).
 *
 * Checks:
 *   1. React Rules-of-Hooks (TypeScript AST) across `src/`.
 *   2. TypeScript + Vite production build (`npm run build`).
 *   3. Critical Android native, accessibility, OOM, and OneDrive sync security invariants.
 *   4. Privacy & secret hygiene scan across Android frontend, Rust, and Kotlin sources.
 *   5. Optional `--rust`: `cargo test --lib` + `cargo build --target aarch64-linux-android --lib`.
 *   6. Optional `--gradle`: isolated `:app:compileDebugKotlin :app:processDebugMainManifest` check.
 *
 * Usage:
 *   node scripts/verify.mjs                 # fast frontend + invariants + hygiene (~5s)
 *   node scripts/verify.mjs --rust          # + host Rust unit tests & ARM64 cross-compile
 *   node scripts/verify.mjs --gradle        # + Kotlin & AndroidManifest compile check
 *   node scripts/verify.mjs --rust --gradle # full Android verification
 */

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

const args = process.argv.slice(2);
const runRust = args.includes("--rust");
const runGradle = args.includes("--gradle");
const skipBuild = args.includes("--skip-build");

const failures = [];
function fail(section, msg) {
  failures.push(`[${section}] ${msg}`);
  console.error(`  FAIL: ${msg}`);
}
function pass(msg) {
  console.log(`  OK: ${msg}`);
}
function walkFiles(dir, predicate, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      if (["node_modules", "dist", "target", ".git", ".gradle", ".kotlin", "build"].includes(ent.name)) continue;
      walkFiles(full, predicate, out);
    } else if (predicate(full, ent.name)) {
      out.push(full);
    }
  }
  return out;
}

// 1. React Rules-of-Hooks AST Check
function checkReactHooks() {
  console.log("\n[1/4] React Rules-of-Hooks (TypeScript AST)");
  const HOOK_RE = /^use[A-Z]/;
  const TARGET_FN_RE = /^(?:[A-Z]|use[A-Z])/;
  const files = walkFiles(path.join(REPO_ROOT, "src"), (_, name) => name.endsWith(".tsx") || name.endsWith(".ts"));
  let checkedComponents = 0;
  const before = failures.length;

  function isHookCall(node) {
    if (!ts.isCallExpression(node)) return null;
    const expr = node.expression;
    if (ts.isIdentifier(expr) && HOOK_RE.test(expr.text)) return expr.text;
    if (ts.isPropertyAccessExpression(expr) && ts.isIdentifier(expr.expression) && expr.expression.text === "React" && HOOK_RE.test(expr.name.text)) {
      return `React.${expr.name.text}`;
    }
    return null;
  }

  function scanBody(sf, rel, compName, body) {
    if (!ts.isBlock(body)) return;
    checkedComponents++;
    let earlyReturnLine = null;
    function visit(node, inCond) {
      if (ts.isFunctionLike(node)) return;
      const hook = isHookCall(node);
      if (hook) {
        const line = sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1;
        if (earlyReturnLine !== null) fail("hooks", `${rel}:${line} (${compName}): '${hook}()' after early return on line ${earlyReturnLine}`);
        else if (inCond) fail("hooks", `${rel}:${line} (${compName}): '${hook}()' called conditionally`);
      }
      const nextCond =
        inCond || ts.isIfStatement(node) || ts.isConditionalExpression(node) || ts.isSwitchStatement(node) ||
        ts.isForStatement(node) || ts.isForInStatement(node) || ts.isForOfStatement(node) ||
        ts.isWhileStatement(node) || ts.isDoStatement(node);
      ts.forEachChild(node, (c) => visit(c, nextCond));
    }
    function hasDirectReturn(stmt) {
      if (ts.isReturnStatement(stmt)) return true;
      if (ts.isBlock(stmt)) return stmt.statements.some(hasDirectReturn);
      if (ts.isIfStatement(stmt)) return hasDirectReturn(stmt.thenStatement) || (stmt.elseStatement ? hasDirectReturn(stmt.elseStatement) : false);
      return false;
    }
    for (const stmt of body.statements) {
      visit(stmt, false);
      if (earlyReturnLine === null && hasDirectReturn(stmt) && stmt !== body.statements[body.statements.length - 1]) {
        earlyReturnLine = sf.getLineAndCharacterOfPosition(stmt.getStart(sf)).line + 1;
      }
    }
  }

  for (const file of files) {
    const src = fs.readFileSync(file, "utf8");
    const rel = path.relative(REPO_ROOT, file);
    const sf = ts.createSourceFile(file, src, ts.ScriptTarget.Latest, true, file.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    function walk(node) {
      if (ts.isFunctionDeclaration(node) && node.name && TARGET_FN_RE.test(node.name.text) && node.body) {
        scanBody(sf, rel, node.name.text, node.body);
      } else if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && TARGET_FN_RE.test(node.name.text) && node.initializer && (ts.isArrowFunction(node.initializer) || ts.isFunctionExpression(node.initializer))) {
        scanBody(sf, rel, node.name.text, node.initializer.body);
      }
      ts.forEachChild(node, walk);
    }
    walk(sf);
  }
  if (failures.length === before) pass(`Scanned ${files.length} TS/TSX files (${checkedComponents} components/hooks) — zero hook-order violations.`);
}

// 2. Frontend TypeScript & Vite build
function checkBuild() {
  console.log("\n[2/4] Android Frontend TypeScript & Vite build");
  if (skipBuild) { pass("Skipped (--skip-build)."); return; }
  const npm = process.platform === "win32" ? "npm.cmd" : "npm";
  const res = spawnSync(npm, ["run", "build"], { cwd: REPO_ROOT, encoding: "utf8", shell: process.platform === "win32" });
  if (res.status !== 0) {
    fail("build", `npm run build failed (exit ${res.status}):\n${res.stdout}\n${res.stderr}`);
  } else {
    pass("tsc && vite build succeeded.");
  }
}

// 3. Critical Android Native, Crash, OOM & Sync Invariants
function checkAndroidInvariants() {
  console.log("\n[3/4] Critical Android Native, Accessibility & Sync Invariants");
  const read = (...p) => fs.readFileSync(path.join(REPO_ROOT, ...p), "utf8");
  const before = failures.length;

  const indexHtml = read("index.html");
  if (/user-scalable\s*=\s*no|maximum-scale\s*=\s*1(\.0)?/i.test(indexHtml)) {
    fail("invariants", "index.html must not block pinch-zoom (WCAG 1.4.4)");
  }
  const mainTsx = read("src", "main.tsx");
  if (!mainTsx.includes("ErrorBoundary")) {
    fail("invariants", "src/main.tsx must wrap app in ErrorBoundary");
  }
  const manifest = read("src-tauri", "gen", "android", "app", "src", "main", "AndroidManifest.xml");
  if (!/CallAccessibilityService[\s\S]{0,250}android:exported="true"/.test(manifest)) {
    fail("invariants", "AndroidManifest.xml CallAccessibilityService must set android:exported=\"true\" for Android 12-15");
  }
  if (!manifest.includes('android:scheme="seda"') || !manifest.includes('android:pathPrefix="/onedrive"')) {
    fail("invariants", "AndroidManifest.xml must register seda://auth/onedrive OAuth redirect intent-filter");
  }
  const ktDir = path.join("src-tauri", "gen", "android", "app", "src", "main", "java", "com", "seda", "mobile");
  const procKt = read(ktDir, "ProcessingService.kt");
  if (!procKt.includes("override fun onTimeout")) {
    fail("invariants", "ProcessingService.kt must implement Android 15 onTimeout(startId, fgsType)");
  }
  const recKt = read(ktDir, "RecordingService.kt");
  if (!recKt.includes("sessionGen")) {
    fail("invariants", "RecordingService.kt must guard stopForeground/stopSelf with sessionGen");
  }
  const decKt = read(ktDir, "AudioDecoder.kt");
  if (!decKt.includes("isBlockedSelfUri") || !decKt.includes("ENCODING_PCM_FLOAT")) {
    fail("invariants", "AudioDecoder.kt must enforce isBlockedSelfUri and ENCODING_PCM_FLOAT support");
  }
  const a11yKt = read(ktDir, "CallAccessibilityService.kt");
  if (!a11yKt.includes("mainExecutor")) {
    fail("invariants", "CallAccessibilityService.kt must use mainExecutor (no leaked single-thread executor race)");
  }
  const mainKt = read(ktDir, "MainActivity.kt");
  if (!mainKt.includes("AndroidKeyStore") || !mainKt.includes("seda-oauth-callback")) {
    fail("invariants", "MainActivity.kt must wrap sync credentials via AndroidKeyStore and handle seda-oauth-callback");
  }
  const llmRs = read("src-tauri", "src", "llm.rs");
  if (!llmRs.includes("PR_SET_PDEATHSIG") || !llmRs.includes("--cors-origins")) {
    fail("invariants", "llm.rs must enforce PR_SET_PDEATHSIG(SIGKILL) and --cors-origins loopback restriction");
  }
  const storeRs = read("src-tauri", "src", "store.rs");
  if (!storeRs.includes("update_meeting_transcript_no_index")) {
    fail("invariants", "store.rs must keep update_meeting_transcript_no_index (prevents O(N^2) FTS rebuild & my_notes clobber)");
  }
  const callsTsx = read("src", "views", "Calls.tsx");
  if (!callsTsx.includes("docSeqRef") || !callsTsx.includes("Retry notes")) {
    fail("invariants", "Calls.tsx must keep docSeqRef edit-preservation guard and Retry notes recovery");
  }
  const cleanCopyTs = read("src", "lib", "cleanCopy.ts");
  if (!cleanCopyTs.includes("frag.normalize()")) {
    fail("invariants", "src/lib/cleanCopy.ts must normalize stripped fragments for clean bullet copy");
  }
  const updateRs = read("src-tauri", "src", "update.rs");
  if (!updateRs.includes("prerelease")) {
    fail("invariants", "update.rs must skip GitHub prereleases");
  }
  const srcFiles = walkFiles(path.join(REPO_ROOT, "src"), (_, name) => /\.(ts|tsx)$/.test(name));
  for (const f of srcFiles) {
    if (/99\+/.test(fs.readFileSync(f, "utf8"))) {
      fail("invariants", `${path.relative(REPO_ROOT, f)} still claims "99+" languages (must use honest 20+ scope)`);
    }
  }
  const syncCrypto = read("src-tauri", "src", "sync", "crypto.rs");
  const syncMod = read("src-tauri", "src", "sync", "mod.rs");
  const syncAuth = read("src-tauri", "src", "sync", "auth.rs");
  const syncTransport = read("src-tauri", "src", "sync", "transport.rs");
  const buildGradle = read("src-tauri", "gen", "android", "app", "build.gradle.kts");
  if (!syncCrypto.includes("PBKDF2_ITERATIONS: u32 = 310_000") || !syncCrypto.includes("EnvelopeError::Unauthenticated")) {
    fail("invariants", "sync/crypto.rs must enforce PBKDF2_ITERATIONS = 310_000 and reject plaintext envelopes via EnvelopeError::Unauthenticated");
  }
  if (!syncMod.includes("SyncError::VaultDowngraded") || !syncMod.includes("remote_doc.sync_id != sid")) {
    fail("invariants", "sync/mod.rs must fail closed on VaultDowngraded and bind MeetingDoc.sync_id == sid");
  }
  if (!syncAuth.includes("#[cfg(not(test))]") || syncAuth.includes("Sha256::new()")) {
    fail("invariants", "sync/auth.rs must fail closed under #[cfg(not(test))] and never fall back to a deterministic path-derived wrap key");
  }
  if (!syncTransport.includes(".https_only(true)") || !syncTransport.includes("Files.ReadWrite.AppFolder") || !syncTransport.includes("without_url()")) {
    fail("invariants", "sync/transport.rs must enforce https_only(true), AppFolder scope, and without_url() error scrubbing");
  }
  if (/getByName\("release"\)[\s\S]{0,160}signingConfigs\.getByName\("debug"\)/.test(buildGradle)) {
    fail("invariants", "build.gradle.kts must never sign release builds with the debug signingConfig");
  }
  if (!mainKt.includes("archive.longVersionCode <= installed.longVersionCode") || !mainKt.includes("shareIo")) {
    fail("invariants", "MainActivity.kt must reject <= installed.longVersionCode and isolate content:// decodes on shareIo");
  }
  if (!a11yKt.includes("recentVoip")) {
    fail("invariants", "CallAccessibilityService.kt must corroborate MODE_IN_COMMUNICATION against a recent allowlisted VoIP app");
  }
  if (!decKt.includes("MAX_INPUT_BYTES") || !decKt.includes("MAX_SKIP_BYTES")) {
    fail("invariants", "AudioDecoder.kt must enforce MAX_INPUT_BYTES and MAX_SKIP_BYTES caps");
  }
  if (failures.length === before) {
    pass("All v0.4.4–current Android native, OOM, live-edit, copy, Keystore, accessibility, updater, and sync security invariants verified.");
  }
}

// 4. Privacy & Secret Hygiene
function checkHygiene() {
  console.log("\n[4/4] Privacy & Secret Hygiene Audit");
  const scanDirs = ["src", "src-tauri/src", "src-tauri/gen/android/app/src"];
  const forbidden = [
    { name: "Entra/Azure client secret", re: /[A-Za-z0-9_~.-]{3}8Q~[A-Za-z0-9_~.-]{20,}/ },
    { name: "Hardcoded credential", re: /(?:tenantId|sellerId|clientId|clientSecret)\s*[:=]\s*["'][0-9a-fA-F-]{8,}["']/i },
    { name: "Personal email/tenant domain", re: /[A-Za-z0-9._%+-]+@(?:hotmail\.com|onmicrosoft\.com)/i },
    { name: "Hardcoded local user/project path", re: /[A-Z]:\\{1,2}Users\\{1,2}(?!(?:Alex|Alice|Bob|User|Example|YourName|you|x)\\{1,2})[A-Za-z0-9._-]+\\{1,2}|[A-Z]:\\{1,2}Projects\\{1,2}[A-Za-z0-9._-]+/i },
  ];
  let scanned = 0;
  const before = failures.length;
  for (const relDir of scanDirs) {
    const files = walkFiles(path.join(REPO_ROOT, relDir), (_, name) => /\.(ts|tsx|js|mjs|css|rs|kt|xml|json|toml)$/i.test(name));
    for (const f of files) {
      scanned++;
      const text = fs.readFileSync(f, "utf8");
      for (const rule of forbidden) {
        if (rule.re.test(text)) fail("hygiene", `${path.relative(REPO_ROOT, f)} matched forbidden pattern: ${rule.name}`);
      }
    }
  }
  if (failures.length === before) pass(`Scanned ${scanned} Android source files — zero secrets, PII, or local paths.`);
}

// 5. Optional Rust Tests + ARM64 Cross-Compile (--rust)
function checkRust() {
  const cwd = path.join(REPO_ROOT, "src-tauri");
  console.log("\n[Rust] Running Android host tests (cargo test --lib)");
  const t = spawnSync("cargo", ["test", "--lib"], { cwd, stdio: "inherit", shell: process.platform === "win32" });
  if (t.status !== 0) fail("rust", `Android cargo test --lib failed (exit ${t.status})`);
  else pass("Android host Rust unit tests passed.");

  console.log("\n[Rust] Running ARM64 Android cross-compile (cargo build --target aarch64-linux-android --lib)");
  const b = spawnSync("cargo", ["build", "--target", "aarch64-linux-android", "--lib"], { cwd, stdio: "inherit", shell: process.platform === "win32" });
  if (b.status !== 0) fail("rust", `ARM64 cross-compile failed (exit ${b.status})`);
  else pass("ARM64 Android Rust library compiled cleanly.");
}

// 6. Optional Isolated Gradle Kotlin + Manifest Check (--gradle)
function checkGradle() {
  if (process.platform !== "win32") {
    pass("Skipping Windows isolated Gradle wrapper on non-Windows host.");
    return;
  }
  console.log("\n[Gradle] Running isolated :app:compileDebugKotlin :app:processDebugMainManifest");
  const ps = `
$tmp = Join-Path $env:TEMP ("seda-kt-verify-" + $PID)
try {
  New-Item -ItemType Directory -Force -Path $tmp | Out-Null
  robocopy '${path.join(REPO_ROOT, "src-tauri", "gen", "android").replace(/'/g, "''")}' $tmp /E /XD .gradle .kotlin build /NFL /NDL /NJH /NJS /NC /NS | Out-Null
  if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
  $tauriAndroid = (Get-ChildItem "$env:USERPROFILE\\.cargo\\registry\\src\\*\\tauri-*\\mobile\\android" -Directory | Sort-Object FullName -Descending | Select-Object -First 1).FullName
  if (-not $tauriAndroid) { throw "tauri mobile/android not found in cargo registry" }
  $tauriSlash = $tauriAndroid -replace '\\\\', '/'
  Set-Content -Path (Join-Path $tmp "tauri.settings.gradle") -Encoding ASCII -Value "include ':tauri-android'\`nproject(':tauri-android').projectDir = new File('$tauriSlash')"
  if (-not $env:ANDROID_HOME) { $env:ANDROID_HOME = "$env:LOCALAPPDATA\\Android\\Sdk" }
  if (-not $env:JAVA_HOME -and (Test-Path "C:\\Program Files\\Android\\Android Studio\\jbr")) { $env:JAVA_HOME = "C:\\Program Files\\Android\\Android Studio\\jbr" }
  Push-Location $tmp
  & .\\gradlew.bat :app:compileDebugKotlin :app:processDebugMainManifest --no-daemon --no-configuration-cache
  $ec = $LASTEXITCODE
  Pop-Location
  exit $ec
} finally {
  if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue }
}`;
  const res = spawnSync("powershell.exe", ["-NoProfile", "-Command", ps], { stdio: "inherit" });
  if (res.status !== 0) fail("gradle", `Android Kotlin/Manifest compile failed (exit ${res.status})`);
  else pass("Android Kotlin + Manifest compiled cleanly.");
}

function main() {
  checkReactHooks();
  checkBuild();
  checkAndroidInvariants();
  checkHygiene();
  if (runRust) checkRust();
  if (runGradle) checkGradle();

  console.log("\n========================================");
  if (failures.length > 0) {
    console.error(`ANDROID VERIFICATION FAILED (${failures.length} issue(s)):`);
    for (const f of failures) console.error(`  - ${f}`);
    process.exit(1);
  }
  console.log("ALL ANDROID VERIFICATION CHECKS PASSED.");
}

main();
