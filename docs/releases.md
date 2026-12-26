# Releases

`master` is the continuous integration trunk and never triggers public publication. Merging a version PR into the active `release/<major>.<minor>.x` branch requests a GitHub Release ([ADR release-branches-publish-stable-versions](adr/2026-12-21-release-branches-publish-stable-versions.md)). GitHub checks the merged source, builds the packages, creates its `vX.Y.Z` tag and publishes the completed release. No manual tag command or second approval is needed. Ordinary code PRs and branch creation pushes do not publish.

## Downloads

| Package | Contents | Use |
| --- | --- | --- |
| `eu4-harmony-<version>-windows-x64.zip` | `version.dll`, `eu4-harmony/eu4_harmony_core.dll`, `eu4-harmony/fonts/*.ttf` | Extract into the game folder beside `eu4.exe` with the game closed |
| `eu4-harmony-cli-<version>-windows-x64.zip` | `eu4-harmony.exe` | Extract wherever the command line tool is run; it finds the game through Steam or `EU4_GAME_DIR` |

The packages contain no development settings, debug symbols or checksum file. Both come from the same optimized player build. The CLI is optional for players. GitHub also provides its usual source archives.

A framework installed from the ZIP is updated by downloading and extracting a newer ZIP. The local core takes precedence over the Workshop core; Steam does not update that local copy. Remove `eu4_harmony_core.dll` and `fonts/` from the game folder's `eu4-harmony/` directory to use the subscribed Workshop core again. See the [installation instructions](../README.md#installing).

## Publishing a version

Raise `workspace.package.version` in `Cargo.toml` (and optionally set `[workspace.metadata.harmony].codename` to a major-version city codename such as `"Constantinople"`), update every internal package version in `Cargo.lock`, add a nonempty `## X.Y.Z` section to `CHANGELOG.md`, and — for every release after `1.0.1` — prepend the new release entry to `core/release_notes.json`'s newest-first `releases` list (keeping recent releases) with player-facing highlights in all 8 framework UI languages (`english`, `french`, `german`, `spanish`, `simp_chinese`, `trad_chinese`, `japanese`, `korean`). Always keep a canonical three-part stable version (`X.Y.Z`, for example `1.4.0`) — never commit prerelease suffixes or publish GitHub Pre-releases.

All development (features, optimizations, large refactorings, and bug fixes) lands on `master` first, and the Steam Workshop Beta channel rolls directly from clean `origin/master` commits (`--channel beta`) so upcoming changes can soak with testers. Stable releases ship exclusively from a single active `release/<major>.<minor>.x` branch representing the highest published minor line (protected by the `release/*` ruleset: pull requests only, required `ci` check, no force-pushing, and deletable once retired):

- **Minor release (`X.Y.0`)**: when `master` reaches a freeze point, cut `release/X.Y.x` from that `master` commit (creating the branch does not publish). Open a version PR targeting `release/X.Y.x` that raises the workspace version to `X.Y.0` and adds `CHANGELOG.md` and `core/release_notes.json` notes, run the local release gate (`cargo xtask offline-check`, `cargo xtask miri`, `cargo xtask scenario release`), and merge into `release/X.Y.x` to publish the GitHub Release and `vX.Y.0` tag. Once `X.Y.0` is published and stable, delete the previous `release/X.(Y-1).x` branch (immutable `vX.Y.Z` tags preserve full history).
- **Patch release (`X.Y.Z+1`)**: land every fix on `master` first, then cherry-pick only the fix commits onto the single active `release/X.Y.x` branch via a PR (plus the `X.Y.Z+1` version bump and release notes). Merging into `release/X.Y.x` publishes the patch without pulling unrelated features or large refactorings from `master`.
- **Sync back to `master`**: after publishing from `release/X.Y.x`, cherry-pick the version commit (`Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, and `core/release_notes.json`) back to `master` so `master` keeps consistent metadata, Beta builds report the latest baseline version, and the next minor branch inherits an unbroken changelog (pushing to `master` never triggers public publication).

`cargo xtask release` embeds the 8-character Git commit hash into `core.log`, `report.txt`, and the About page so every beta build stays uniquely traceable without altering `Cargo.toml` or slowing down incremental development builds. The same changelog section supplies the GitHub notes and public Workshop change note (converted to BBCode with real newlines), `core/release_notes.json` drives the one-time main-menu update modal and About-page button, and the optional codename appears in the GitHub Release title, in-game corner bar and About page, and framework logs.

Complete the local game-dependent checks appropriate to the runtime changes and merge the version PR into `release/X.Y.x`. That merge is the release approval. The Release workflow compares the workspace version before and after the merge on `release/X.Y.x`. It publishes an increase whose `(major, minor)` matches the branch, skips an unchanged version or new branch creation, and refuses a lowered, malformed, or cross-minor version.

### Writing release notes

Both `CHANGELOG.md` and `core/release_notes.json` are read directly by players:

- **Describe player impact in plain language**: explain what changed for the player and avoid internal engineering jargon (implementation mechanisms, internal subsystem names, or low-level rendering terms). Keep `CHANGELOG.md` free of external URLs so public Steam Workshop change notes do not trigger extra content moderation.
- **Distinguish base-game bug fixes from Harmony bug fixes, using a consistent symptom-first form**:
  - **Base-game (vanilla EU4) bug fixes**:
    - **English**: `Fixed a base-game issue where <complete clause describing the previous symptom>.`
    - **Chinese**: `修复了游戏本体的一个问题，曾导致……` (Simplified) and `修復了遊戲本體的一個問題，曾導致……` (Traditional).
  - **Harmony bug fixes**:
    - **English**: `Fixed an issue where <complete clause describing the previous symptom>.`
    - **Chinese**: `修复了一个问题，曾导致……` (Simplified) and `修復了一個問題，曾導致……` (Traditional).
  - Use past tense or `could` / `would` after `where` in English, keep corner brackets (`「」`, `『』`) in Chinese, and follow the same natural base-game vs. Harmony distinction in the other UI languages (`french`, `german`, `spanish`, `japanese`, `korean`). In `CHANGELOG.md`, group sections with bold headings (`**New features & improvements**`, `**Base-game fixes**`, `**Harmony fixes**`, `**For mod authors**`) rather than `###` so the Steam Workshop BBCode conversion renders cleanly.

### Manual pre-release checklist

Automated `cargo xtask scenario release` runs hidden, muted, and unattended. Before publishing a release with relevant runtime changes, spot-check only the desktop-dependent items that automation cannot observe:

- **Audio perception**: launch visibly with sound (`cargo xtask game start --visible --sound --owner <name>`) and confirm music loudness normalization, leveling, and volume sliders sound clean without clipping or silence.
- **Window & desktop transitions**: minimize/restore and Alt-Tab in borderless and fullscreen modes (plus multi-monitor DPI changes when available) to confirm Direct3D9 recovery, cursor confinement, and Framework UI sharpness.
- **Visual CJK & Workshop spot-check**: glance at live CJK typography (body, headings, map names, edit boxes) and rendered Steam Workshop cover/showcase slides.

The workflow then requires:

- matching workspace and internal lockfile versions, matching `release/X.Y.x` minor line, and a nonempty change note;
- the selected source already merged into `origin/release/X.Y.x`;
- the existing CI checks for that exact source;
- a successful optimized player build and exact package validation.

After those checks it creates the annotated version tag at the selected commit, uploads and checks both ZIPs in a draft, and makes the release public. An existing tag must select exactly the same commit; the workflow never moves it. The release branch advancing while the job runs does not change the selected source.

The tag and Release are created in the same workflow. A tag created with GitHub's normal workflow token does not trigger another push workflow. Only the publication job has contents-write permission; no personal token, Steam credentials or self-hosted runner is required.

CI runs formatting, builds, tests and all clippy configurations. It does not have EU4 and cannot perform offline dependency-point checks or running-game scenarios. The actual packages use the optimized `player` profile, separate from CI's unoptimized release-profile checks. GitHub packaging needs neither the game nor Steam.

## Optional preparation

A manual preparation run on `master` or `release/X.Y.x` checks the configuration, source and packages without creating a tag or publishing:

```bash
gh workflow run release.yml --ref release/1.4.x
```

This is optional and is not a step maintainers must perform for every version. Its Actions artifacts are preparation results, not a GitHub Release. Normal publication starts by merging the version PR into `release/X.Y.x`.

## Failures and retries

Rerun a failed workflow for the same unchanged source. An existing matching tag is reused and a matching draft can have partial attachments repaired before publication. A newer version does not cancel a publication in progress; attempts for the same selected source are serialized.

An already public matching release is complete and its attachments are not overwritten. A conflicting source, tag or missing expected public attachment fails rather than silently repairing a version players may already have downloaded. A delayed older version must not replace a newer version as the latest release.

Do not move a version tag. A fix to source used for publication, including workflow code, needs a new version PR. Changes that keep the workspace version unchanged do not request another publication. Version 0.2.0 remains on its original tag and was published by the earlier tag-triggered workflow.

## Local commands and Workshop upload

`cargo xtask release-check --out target/dist` checks clean source merged into `origin/release/X.Y.x` (or `origin/master` when no remote `release/X.Y.x` branch exists, such as retired lines or local preparation; pass `--branch <name>` to pin `master` or `release/X.Y.x` explicitly) and writes internal `release.json` metadata. It does not need the tag yet. Add `--tag vX.Y.Z` when checking an existing local and remote tag at HEAD. This metadata is passed between workflow jobs and is not a Release attachment.

`cargo xtask release` creates the two ZIPs in `target/dist`, preserving that metadata, and also packs `target/workshop/harmony` (or `target/workshop/harmony-beta` with `--channel beta`). Use `--out <folder>` for another package folder or `--no-workshop` to skip the Workshop item. Every archive is checked for its exact file set and bytes against the player build.

Workshop upload is independent of GitHub publication. For the public channel, after GitHub Actions finishes publishing the `vX.Y.Z` tag and GitHub Release, from a clean checkout of that version tag (in a worktree or detached checkout so the main checkout can stay on `master`), build the media covers, pack the exact published GitHub Release framework ZIP into `target/workshop/harmony/` (so Steam Workshop and GitHub Release ship byte-identical DLLs), and upload locally through the signed-in desktop Steam client:

```bash
python workshop/media/build.py
cargo xtask workshop-pack-release
cargo xtask workshop-upload
```

`cargo xtask workshop-pack-release` verifies the checked-out `vX.Y.Z` tag, downloads the matching `eu4-harmony-X.Y.Z-windows-x64.zip` from GitHub Releases (checking its `target_commitish`, exact file set, and PE invariants; pass `--archive <path>` to use a pre-downloaded ZIP), and stamps the packed Workshop folder as coming from the GitHub Release. `cargo xtask workshop-upload` refuses local builds for the public channel unless `--allow-local-build` is passed explicitly.

For the beta channel (`beta_published_file_id` in `workshop/item.toml`), no version tag or GitHub Release is required: pack and upload any clean commit merged into `origin/master`, or any clean commit on a `release/X.Y.x` branch before tagging with `--allow-branch`, optionally passing `--note "..."`:

```bash
python workshop/media/build.py
cargo xtask release --channel beta
cargo xtask workshop-upload --channel beta                 # from origin/master
cargo xtask workshop-upload --channel beta --allow-branch  # from release/X.Y.x
```

Authentication reuses the running desktop Steam client via EU4's `steam_api64.dll` (`ISteamUGC` v016) without displacing the desktop session. Pass `--sync-page` alongside `workshop-upload`, or run `cargo xtask workshop-sync-page [--channel beta]` independently, to sync all 5 localized titles (`workshop/item.toml` `[titles]`), BBCode descriptions, tags, cover image and 5 showcase slides without touching visibility. Use `cargo xtask workshop-status [--channel beta]` for a read-only check of the signed-in account and live item metadata. Public uploads require the existing local and remote tag to select HEAD, that commit merged into `origin/release/X.Y.x` (or `origin/master` for retired lines), and the packed stamp, version, channel and item id to match. A detached checkout is supported. Upload never creates or moves a tag. Initial creation of a channel's Workshop item uses `--create` (with `--channel public` or `--channel beta`) and records its id in `workshop/item.toml`; see [development tools](dev-tools.md#the-first-upload).

## Synchronized major-release trio launch

Harmony (`eu4-harmony`) and its two first-party companion extensions ([eu4-regional-combat](https://github.com/KisinTheFlame/eu4-regional-combat) and [eu4-convenience-tools](https://github.com/KisinTheFlame/eu4-convenience-tools)) each maintain an existing beta Workshop item and defer creation of their new public Workshop items until launch day so all three enter Steam's newly-published discovery window together with zero broken cross-links.

1. **Create the three private public items on launch day** (do not flip visibility to Public yet):
   - In `eu4-harmony`: run `python workshop/media/build.py`, `cargo xtask release`, and `cargo xtask workshop-upload --create` to obtain Harmony's new public `published_file_id`.
   - In `eu4-regional-combat` and `eu4-convenience-tools`: run `.\workshop\upload.ps1 -Channel public -Create` in each repository (private by default) to create their public items through `eu4-harmony workshop` and record their new `published_file_id` values in `workshop/workshop.toml` and `workshop/item.toml`.
2. **Backfill all three public IDs and bump Harmony's version**:
   - In `eu4-harmony`: set `workspace.package.version = "1.0.0"`, `[workspace.metadata.harmony].codename = "Constantinople"` in `Cargo.toml`, update `Cargo.lock` and `CHANGELOG.md`, update `published_file_id` and `[featured_mods]` in `workshop/item.toml`, and update the Workshop IDs in `README*.md` and `workshop/description.*.bbcode`. Merge the version PR so GitHub publishes the `v1.0.0` tag and ZIPs.
   - In `eu4-regional-combat` and `eu4-convenience-tools`: record the new `published_file_id`, `required_public_item` (and `required_items` in `[channels.public]` of `workshop/workshop.toml`), and companion mod ID in `workshop/item.toml`, update `workshop/description.*.bbcode` and `README*.md`, and update `minimum_harmony_version` if needed.
3. **Upload the final public packages and sync all pages with baked IDs**:
   - In `eu4-harmony`: from a clean checkout of `v1.0.0`, rebuild media (`python workshop/media/build.py`), run `cargo xtask workshop-pack-release`, and run `cargo xtask workshop-upload --sync-page` so `version.dll` ships byte-identical to the GitHub Release with both the new public ID and the beta ID whitelisted and all 5 localized titles, BBCode descriptions, tags and showcase slides are synced automatically.
   - In both companion repositories: run `.\workshop\upload.ps1 -Channel public -SyncPage -Note "Initial public release for Harmony 1.0.0"` (which rebuilds showcase media, checks/packages `mod/`, stamps the public `descriptor.mod`, and uploads content alongside all 5 localized titles/descriptions, 3 showcase slides, tags, and Harmony's required item ID via `eu4-harmony workshop`).
4. **Create the official collection while still Private**:
   - Create an official **EU4 Harmony Collection** containing all three public items so players can subscribe in one click.
5. **Flip all three items and the Collection to Public together** (using `--visibility public` on `cargo xtask workshop-sync-page` and `eu4-harmony workshop sync-page`), then update the three older Beta items' top notices pointing players to the new public releases (`cargo xtask workshop-sync-page --channel beta` and `eu4-harmony workshop sync-page --config workshop\workshop.toml --channel beta`).
