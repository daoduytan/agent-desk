---
name: release-macos
description: >-
  Use when cutting, tagging, or publishing a new Agent Desk macOS release version
  (patch, minor, major, or explicit X.Y.Z) to GitHub Releases.
---

# Release macOS (`agent-desk`)

End-to-end automated release runbook for `agent-desk-with-rust`. Runs fully from preflight through GitHub Actions verification without manual handoffs once the target version is known.

## Target Version

- Accept `patch`, `minor`, `major`, or an explicit SemVer `X.Y.Z` (e.g. `/release-macos patch` or `/release-macos 0.2.1`).
- If the user did not specify a version or bump kind, ask **one** short question (`patch` / `minor` / custom `X.Y.Z`) before editing files.

## Procedure

### 1. Preflight Checks

Run in one command:
```bash
git status -sb && git branch --no-merged main && git config user.email && git tag --list 'v*' --sort=-v:refname | head -n 5
```

Stop and report before proceeding if:
- Current branch is not `main`, or working tree is dirty.
- `main` is behind `origin/main` (run `git fetch origin --tags` first to verify).
- `git config user.email` is a personal email instead of GitHub noreply (`17805870+daoduytan@users.noreply.github.com`).
- Unmerged local branches contain work the user expected in this release (warn and confirm if ambiguous).

### 2. Bump Version Across All Manifests

Run the bundled helper script via `python3`:
```bash
python3 .agents/skills/release-macos/scripts/bump-version.py <patch|minor|major|X.Y.Z>
```

This atomically updates and validates:
- `Cargo.toml` (`[workspace.package].version`)
- `crates/app/assets/Info.plist` (`CFBundleShortVersionString` and integer `CFBundleVersion + 1`)
- `web/package.json` (`version`)
- `web/src/App.tsx` (`DEFAULT_APP_INFO.version`)

### 3. Clean Old Workspace Dev Artifacts, Rebuild PWA & Run Verification Gate

1. Prune previous-version workspace artifacts in `target/debug/` before rebuilding (keeps external dependencies like `gpui` cached; zero extra compile time since bumping the version already invalidates workspace crate hashes):
   ```bash
   cargo clean --workspace --profile dev
   ```
2. Rebuild `web/dist` so the embedded mobile PWA reflects the new version:
   ```bash
   (cd web && npm run build)
   ```
3. Run the full `AGENTS.md` gate (also updates `Cargo.lock` for the 3 workspace crates):
   ```bash
   cargo fmt --all -- --check
   DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
   DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
   DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
   ```
   - Set `NotificationTimeoutSeconds` (120s). Retry `cargo test --workspace` with `BypassSandbox: true` if macOS sandbox blocks localhost TCP socket tests.
   - If `git diff` accidentally contains local user paths or secrets, stop and fix before committing.

### 4. Commit, Tag, and Push

Use `BypassSandbox: true` if sandbox blocks `.git/index.lock` or GitHub SSH:
```bash
git add Cargo.toml Cargo.lock crates/app/assets/Info.plist web/package.json web/src/App.tsx && git add -A web/dist
git commit -m "chore(release): bump version to X.Y.Z"
git tag -a vX.Y.Z -m "Agent Desk vX.Y.Z"
git push origin main
git push origin vX.Y.Z
```

Push `main` before pushing `vX.Y.Z` so `.github/workflows/release-macos.yml` on `main` is always up to date when the tag trigger fires.

### 5. Monitor CI & Verify `latest.json`

1. Poll GitHub Actions via public API (use `schedule` timer if waiting >30s; never shell `sleep` loops):
   ```bash
   curl -sS -H "Accept: application/vnd.github+json" "https://api.github.com/repos/daoduytan/agent-desk/actions/runs?per_page=3"
   ```
2. Once the `Release macOS (arm64)` run for `vX.Y.Z` finishes with `conclusion == "success"`, verify the live updater endpoint:
   ```bash
   curl -sSL "https://github.com/daoduytan/agent-desk/releases/latest/download/latest.json"
   ```
   Confirm `"version": "X.Y.Z"`, `"tag": "vX.Y.Z"`, and non-empty `sha256` / `downloadUrl` / `dmgUrl`.
3. Report the release link, workflow run link, and confirm users can click **Settings → App Updates → Check for Updates**.

## Failure Recovery

| Problem | Fix |
| :--- | :--- |
| Tag `vX.Y.Z` already exists on remote | Never overwrite a published release tag casually; bump to next patch version instead unless the failed release was unpublished. |
| Workflow fails after tag push | Inspect failing step via `actions/runs/<id>/jobs`, fix on a branch, merge to `main`, then decide whether to re-run failed job or cut next patch. |
| `web/dist` has stale hashed assets | Stage deletions too (`git add -A web/dist`) so old `index-*.js` files are removed. |
