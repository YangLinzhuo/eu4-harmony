# Changelog

What changed in each version of Harmony that players and mod authors notice. Merging a version PR automatically publishes its section as the GitHub Release notes; a local Steam Workshop upload uses the same section as its change note (`cargo xtask workshop-upload`).

## 1.5.2

**New features & improvements**

- **Eliminated antivirus false positives on the crash-dump file**: Removed the separate `eu4_harmony_crash_dumps.dll` file and cleaned up its leftover Windows registration automatically on startup, avoiding Windows Defender and antivirus false positives. Built-in crash logs, troubleshooting bundles, and the optional Windows crash-dump setting under Advanced continue to work as before.

The core updates through Steam Workshop automatically on launch. Manual framework downloads now contain only `version.dll`, `eu4-harmony\eu4_harmony_core.dll`, and bundled fonts.

## 1.5.1

**New features & improvements**

- **Further reduced antivirus false positives**: Updated the crash-dump helper so Windows Defender and other antivirus programs are far less likely to flag it as a false positive, and kept it unchanged across routine Harmony updates.

## 1.5.0

**New features & improvements**

- **Smoother map panning while time is advancing**: Eliminated periodic stutters when dragging or panning the map at high speed while keeping clicks, zooming, and tooltips responsive.
- **Coexistence and in-game switching with other `version.dll` mods**: Harmony can now share the game folder with another mod that uses `version.dll`, and you can switch between them from the Advanced settings page without moving files by hand.
- **Fewer antivirus false positives**: Routine Harmony updates now leave `version.dll` untouched unless it actually needs a change, reducing Windows Defender and other antivirus false-positive alerts.
- **More helpful troubleshooting bundles**: Troubleshooting bundles and startup reports now include your PC hardware details and basic CPU, GPU, memory, and disk usage summaries to help diagnose crashes and slowdowns (saved locally only, never uploaded).
- **Faster Harmony Mods**: Sped up Harmony Mods so mods built on Harmony respond noticeably faster in game.

**Harmony fixes**

- **Garbled or cut-off CJK text in institution tooltips**: Fixed an issue where certain Chinese, Japanese, or Korean characters in institution spread and other tooltips could cut off the rest of the line and show garbled symbols.

**For mod authors**

- **Backward-compatible API 0.4 and expanded army & monument capabilities**: Minor API versions are now backward compatible across `0.x`. Updated army state fields and order checks for API `0.4` (including exiled and sieging status), added `army.travel_time` to estimate land army march duration without issuing a move order, added acting-country overrides for scoped queries, and added world-wide monument queries (`monument.all`) along with monument upgrade duration and boost days.

The core updates through Steam Workshop automatically on launch (and `version.dll` updates automatically only when needed). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.4.2.

## 1.4.2

**New features & improvements**

- **Smoother response with high-polling-rate mice**: Reduced UI overhead during rapid mouse movement and tooltip hover checks, keeping pointer movement and screen updates smoother.

**Base-game fixes**

- **Crash in monument construction checks with large mods**: Fixed a base-game issue where mods adding many monuments could crash when checking monument construction conditions.
- **Crash when units move between provinces with overlapping positions**: Fixed a base-game issue where units moving between two adjacent provinces with identical unit or port coordinates could crash the game.

**Harmony fixes**

- **Event options or button labels permanently showing `?`**: Fixed an issue where event options and button text could permanently render as `?` when a font page ran out of room.
- **Extra overhead on the main menu and during high-speed minimap redraws**: Fixed an issue where the main menu and high-speed minimap updates repeatedly committed and released memory, adding unnecessary frame overhead.

## 1.4.1

**New features & improvements**

- **Smoother outliner updates during bulk actions**: Reduced refresh overhead when the outliner rapidly adds or removes many entries, keeping the interface smoother during large bursts of building construction or recruitment.

**Harmony fixes**

- **Severe frame drops during bulk actions with an extension window open**: Fixed an issue where frequent outliner updates while an extension window was open could cause severe frame drops and stuttering (for example during batch construction).

## 1.4.0

**New features & improvements**

- **Faster startup (especially for large mods)**: Sped up script, font, and localisation loading during startup, switched 3D models to load on demand, and cached background music loudness analysis results so the game reaches the main menu noticeably faster.
- **Faster save loading, local saving, and save-list opening**: Sped up save extraction, parsing, local saving, and Saved Games list scanning and sorting, cutting wait times when loading, saving, or opening the Load Game screen.
- **Faster in-game ticks and fewer action stutters**: Optimized war declarations and call-to-arms updates, top-bar alert refreshes, government-reform and province-name map updates, late-game AI and multi-core scheduling, and common large-mod bottlenecks.
- **More responsive controls and continuous 3D animations at high speed**: Improved pointer responsiveness and camera smoothness while time is advancing, and kept 3D unit animations and particle effects advancing smoothly during fast ticks.
- **Vertical sync toggle and full-coverage frame rate limit**: Added a Vertical sync toggle to the Display settings page; when vertical sync is off, the frame rate limit now applies to all rendered frames.
- **Full-text tooltips for truncated read-only text and compact mercenary leader skills**: Hovering over read-only text boxes shortened with an ellipsis now shows the full text in the tooltip, and cramped mercenary leader skills automatically compact their layout to avoid truncation.
- **Optical vertical text centering and streamlined UI**: System fonts, Harmony windows, and extension window titles now center vertically on their visual ink center; the bottom-right Harmony bar is now a compact two-row card, and the dimmed overlay notices during in-game loads and returns to the main menu have been removed.
- **Lower framework memory usage**: Trimmed Harmony's own caches and ensured temporary buffers are reclaimed promptly on save switches and idle periods.
- **Reduced antivirus false positives**: Added standard Windows version metadata to shipped Harmony binaries and updated low-level internals to reduce antivirus heuristic triggers.

**Base-game fixes**

- **Memory leak from dismissed or expired message items**: Fixed a base-game issue where right-clicking a message list item, letting it expire after 90 days, or loading a save in-game leaked its hidden message popup instead of freeing it.
- **Repeated error-log spam for missing font colors**: Fixed a base-game issue where fonts lacking a color code repeatedly wrote large numbers of duplicate entries to `error.log`.

**Harmony fixes**

- **Province header text peeking through the State tab**: Fixed an issue where switching a province window to the State tab could let edges of the province title text show through the transparent top border and intercept clicks.
- **Background music analyzed while loudness normalization was off**: Fixed an issue where switching music tracks still read and analyzed audio files in the background even when music loudness normalization was disabled.

**For mod authors**

- **Warnings for deep or cyclic event scope chains**: Harmony now logs a rate-limited warning to `core.log` when an event triggers with a deep or cyclic scope chain (`ROOT` / `FROM` / `PREV`), helping mod authors locate recursive event loops before a crash or memory exhaustion.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.14.

## 1.3.14

**Harmony fixes**

- **Brief freezes when event windows pop up**: Fixed an issue where event windows popping up while the game was advancing could briefly freeze the display.
- **Intermittent stutters or slowdowns while advancing time**: Fixed an issue where file reads or audio playback during active play could force simulation progress to wait on frame presentation, causing intermittent stutters or slower day ticks.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.13.

## 1.3.13

**New features & improvements**

- **Default Simplified Chinese fonts**: Optimized the default Simplified Chinese body and heading fonts.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.12.

## 1.3.12

**Harmony fixes**

- **Ironman saves missing from the in-game load list**: Fixed an issue where opening the Load Game window during an ironman game hid ironman saves and their backup files from the save list.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.11.

## 1.3.11

**Harmony fixes**

- **Frame-rate drops with open mod windows**: Fixed an issue where keeping a Harmony mod window open (such as large batch-action panels) could noticeably lower frame rate even while the window was idle.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.10.

## 1.3.10

**Harmony fixes**

- **Invisible event buttons or crashes on monthly triggers**: Fixed an issue where events triggered during monthly updates (such as government mechanic threshold events) could render invisible option buttons or crash the game at month-end.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.9.

## 1.3.9

**For mod authors**

- **Building catalog, macrobuilder ranking, and dynamic mod windows**: Harmony Mods can now discover all vanilla and custom mod buildings, rank buildable provinces (including subjects) by benefit per cost, inspect the active building panel layout, and update their custom window layouts at runtime.
- **Tributary tribute inspection and switching**: Harmony Mods can now inspect a tributary's current tribute type, expected yearly tribute amounts, and cooldown, and switch tribute types through the game's standard action queue.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.8.

## 1.3.8

**New features & improvements**

- **Silent vanilla fallback after unsubscribing**: Leaving `version.dll` in the game folder after unsubscribing from Harmony on the Steam Workshop now launches vanilla EU4 silently instead of showing a missing-core warning box.
- **Clearer Windows startup and update prompts**: Startup, update, and proxy dialogs now use matching info, warning, and error icons with clearer messages in all 8 languages for outdated Windows versions, game version mismatches, and antivirus blocks, while mod notices stay inside the game's notice window.

**Harmony fixes**

- **Single-line text box tooltips with Chinese text or color codes**: Fixed an issue where hovering over single-line text boxes containing certain Chinese characters could lose the yellow title highlight, unclosed color codes could bleed into the game's tooltip below, and a tooltip read failure could overwrite the game's original tooltip.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.7.

## 1.3.7

**Base-game fixes**

- **War Overview list order flipping on ties**: Fixed a base-game issue where tied participants and battles in the War Overview panel swapped order on every daily refresh, and war leaders were not consistently pinned at the top.
- **Unresponsive enemy war exhaustion sort header**: Fixed a base-game issue where clicking the enemy War Exhaustion sort header in the War Overview panel had no effect.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.6.

## 1.3.6

**Harmony fixes**

- **Startup crash with custom bitmap font mods**: Fixed an issue where custom bitmap fonts (`.fnt` files) containing kerning entries after non-ASCII characters (such as certain Chinese or CJK font mods) could crash the game while loading graphics before reaching the main menu.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.5.

## 1.3.5

**Harmony fixes**

- **Legacy-escaped special characters in language mods and saves**: Fixed an issue where extended Latin, Greek, Cyrillic, and other characters encoded with legacy three-byte escapes in language mods or saves decoded into private-use code points instead of real Unicode characters (plain UTF-8 files are unaffected).

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.4.

## 1.3.4

**Harmony fixes**

- **Mod startup crash on accented UTF-8 file paths**: Fixed an issue where mods referencing UTF-8 file paths with accented characters (such as country files with umlauts or diacritics) could fail to open those files and crash during loading, while keeping accented-letter search matching intact.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.3.

## 1.3.3

**Harmony fixes**

- **Extension buttons with UI scaling and overhaul mods**: Fixed an issue where mod buttons added to the bottom-right strip or army panel could overlap vanilla buttons or hide behind the panel when using 2K/4K UI scaling or UI overhaul mods.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.2.

## 1.3.2

**New features & improvements**

- **Lower base-game memory usage**: Further reduced EU4's ongoing memory usage across vanilla and large mods by deduplicating script scope names, compacting trigger switch data, and committing the game's large temporary scratch buffer only while needed.

**Harmony fixes**

- **Loading speed-ups and save-switching stability**: Fixed an issue where the 1.3.0 loading speed-ups could mishandle non-ASCII texture paths, failed save loads, or edge-case save parsing when switching between saves.
- **Monthly tick speed-up edge cases**: Fixed an issue where end-of-month speed-ups could handle dynamic country tags, unusual upkeep modifiers, or timeout fallbacks incorrectly.
- **Clean shutdown and background saves**: Fixed an issue where queued interface callbacks, log writes, or ongoing background save compression could interfere with exiting or restarting the game.
- **Achievements on main-menu direct loads**: Fixed an issue where loading a save directly from the main menu could keep a stale country tag from the last session and disable achievements.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.1.

## 1.3.1

**Harmony fixes**

- **Switching saves on the setup screen**: Fixed an issue where clicking another save on the Single Player setup screen could leave no country selected, disable the Play button, and prevent selecting a country after returning to Historical Starts.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.3.0.

## 1.3.0

**New features & improvements**

- **Faster new-game setup, save list, and save switching**: Significantly sped up starting a new game, opening the Saved Games list, and switching between saves.
- **Smoother end-of-month ticks**: Sped up monthly country and province updates to noticeably reduce end-of-month stutter at high speeds while keeping vanilla game results unchanged.
- **No Windows power throttling**: Every game launch now opts out of Windows power throttling so daily updates, frame pacing, and background or minimized play stay responsive.

**Base-game fixes**

- **Game cursor flicker and broken pointer updates**: Fixed a base-game issue where EU4 passed invalid cursor handles to Windows and reapplied the cursor every frame, causing cursor flicker or broken pointer updates, and prevented background autosaves from interfering with the cursor.

**Harmony fixes**

- **Achievements disabled after in-game loads or menu returns**: Fixed an issue where loading another save in-game (such as reloading a pre-formation save after forming a new tag) or returning to the main menu without restarting could leave the previous country tag behind and disable achievements.
- **Game hanging in Steam on exit**: Fixed an issue where background threads, graphics resources, and log locks were not cleaned up cleanly before exit or restart, which could leave the game hanging on exit in Steam.
- **Windowed-mode tooltip jitter**: Fixed an issue where stationary province tooltips (including tall tooltips) could jitter back and forth in windowed mode while time was advancing.
- **Unlimited frame-rate pacing**: Fixed an issue where running with an unlimited frame rate limit could busy-spin the main thread while waiting on a simulation crossing.
- **Message dispatch during simulation**: Fixed an issue where incoming game message handlers could dispatch directly from the simulation thread instead of the main thread.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.2.0.

## 1.2.0

**New features & improvements**

- **Simplified Chinese pinyin search**: Added pinyin search across the Find/Goto box (provinces, countries, and areas), diplomacy country list, ledger country filter, and message settings search box when playing in Simplified Chinese, supporting full pinyin, initials, mixed queries, and polyphones.
- **Map font size slider & default calibration**: Added a map font size slider (`50%`–`150%` in `5%` steps with live preview) on the **Language and fonts** settings page, and balanced default visual sizes across different system map fonts while keeping the bundled Simplified Chinese map font unchanged at `100%`.
- **UTF-8 Chinese language & add-on mod support**: Added support for UTF-8 BOM script files, UTF-8 punctuation and color codes inside scripts, BOM-less UTF-8 `.yml` localisation files, and culture-based family-first ordering for generated East Asian and Manchu character names.
- **Bundled Simplified Chinese font polish**: Refined character widths, spacing, and the hyphen-minus glyph (`-`) in the bundled Simplified Chinese body and heading fonts at `100%` scale.
- **Lower startup memory**: Reduced startup and peak memory use across vanilla and large overhaul mods.

**Base-game fixes**

- **Achievements window localisation & Simplified Chinese pinyin sort**: Fixed a base-game issue where Steam's English achievement names and descriptions overrode language mod translations while online; the achievements window now prefers game localisation and sorts by pinyin in Simplified Chinese.
- **Nation Designer random ruler traits crash**: Fixed a base-game issue where hovering over a custom nation's ruler with random personality slots in the Nation Designer could crash the game.
- **Garbled text truncation**: Fixed a base-game issue where long custom-nation idea names and unit short names could be cut mid-character into garbled text or unclosed color codes.
- **AI combat balance crash with mods**: Fixed a base-game issue where certain mods that lower AI threat-weight defines could trigger a divide-by-zero crash during AI army evaluation.

**Harmony fixes**

- **Nation Designer crash after in-process menu return**: Fixed an issue where re-entering the Nation Designer and clicking a province after returning to the main menu without restarting could crash the game.
- **Heavily commented mod scripts**: Fixed an issue where mod script files with thousands of consecutive comment lines could cause a stack-overflow crash during startup.
- **Map font outlines**: Fixed an issue where map font outlines could disappear when using mods that replace map font textures, even with map outline enabled.
- **Message log drawing stability**: Fixed an issue where adding or removing rows in the message log while time was running could conflict with screen drawing.
- **Troubleshooting crash dumps**: Fixed an issue where slimmed crash dumps inside troubleshooting files could lose thread call stacks.

**For mod authors**

- Added `subject.liberty_desire` to read live subject liberty desire and thresholds, plus `liberty_desire_change` for ongoing interactions in `subject.options` (compatible with `api_version = "0.3"`).

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.1.2.

## 1.1.2

- **Canal construction crash**: Fixed an issue where building or removing a canal (such as the Suez, Kiel, or Panama Canal) could crash the game while updating canal map graphics.
- **Multi-library Steam detection & startup warning**: Fixed an issue where Harmony could silently fail to load when EU4 and Steam Workshop content lived in different Steam libraries, and added a localized warning dialog before launch if the Harmony core is missing or cannot load (re-copy `version.dll` from the Workshop folder once to get this update on an existing install).
- **More readable crash records**: Crash call stacks in `core.log` now include readable Harmony labels to make troubleshooting reports faster to diagnose.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.1.1.

## 1.1.1

- **Deadband 100% optical calibration for system fonts**: kept well-proportioned fonts (such as bundled Harmony Serif SC, Arial, and Georgia) bit-for-bit unchanged at `100%` while still lifting heavily padded Windows fonts (such as Microsoft YaHei, LXGW WenKai, Source Han Serif JP, Meiryo, Segoe UI, and Calibri) and calming overly tight fonts (such as SimHei and SimSun) without clipping.
- **Multi-version in-game update notes**: the update notes modal now displays every release newer than your last seen version when upgrading across consecutive releases (and shows recent releases up to 5 versions when reopened from **Settings → About**).

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.1.0.

## 1.1.0

- **System font size calibration & per-role size sliders**: calibrated 100% optical sizing for body, heading, and console system fonts so different Windows typefaces sit consistently inside EU4's line boxes, and added 75%–135% size sliders (in 5% steps with live preview and click-to-reset) on the **Language and fonts** settings page.
- **Legacy CJK mod family-first surname support (`¿` prefix)**: supported legacy `¿`-prefixed surnames used by CJK mods (such as *Celestial Empire*) across rulers, heirs, consorts, leaders, advisors, diplomats, dynasty tooltips, and dynasty map mode without mutating dynasty strings in memory or affecting Spanish punctuation.
- **Map font page-growth fix on the main menu & lobby**: rebuilding map country names now also triggers when a map font page grows on the main menu or single-player lobby, preventing missing or stale map glyphs before entering a session.
- **One-time in-game release notes**: Harmony now displays a localized summary once on the main menu after an update (with a toggle to turn automatic popups on or off and an **About** button to reopen the current version's notes anytime; fresh installs remain uninterrupted).

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.0.1.

## 1.0.1

- **Fixed blank or corrupted popup buttons with overlays**: kept the presentation lock held through Direct3D 9 `Present` so third-party overlays (such as Steam Overlay or GPU overlays) cannot overlap off-main-thread popup button rendering and leave buttons blank or showing recycled textures.
- **Fixed Steam & Epic Rich Presence non-ASCII text**: converted game text passed to Steam and Epic Rich Presence cleanly to UTF-8 so localized country names, ruler titles, and war enemies no longer appear garbled or truncated.
- **For mod authors**: `eu4-harmony workshop sync-page` (and `cargo xtask workshop-sync-page`) now replaces Workshop carousel preview images via remove-and-add instead of `ISteamUGC::UpdateItemPreviewFile`, preventing Steam from breaking existing preview image URLs on page syncs.

The core updates through Steam Workshop automatically on launch (and `version.dll` self-updates automatically when newer). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 1.0.0.

## 1.0.0

First public Steam Workshop release of Harmony (**Constantinople**) alongside its first-party companion extensions, **Regional Combat** and **Convenience Tools**.

- **Harmony Serif SC bundled Simplified Chinese fonts**: replaced the bundled Simplified Chinese body, heading, and map defaults with Harmony Serif SC for sharper, period-appropriate typography at 1080p and 4K UI scales.
- **Armies with attached followers**: extensions and remote control can now issue orders to armies that have allied or subject armies attached as followers, while still refusing to override armies attached to another leader.
- **Settings UI & five-language storefront polish**: widened font role labels in **Harmony settings** so `Game console font` and longer localized labels never truncate; updated troubleshooting archive redaction (`lastplayer` / `lasthost` in `settings.txt` without over-redacting normal log text); aligned five-language READMEs, Workshop descriptions, and showcase media.
- **Public Workshop channel baked into `version.dll`**: `version.dll` now includes Harmony's official public Steam Workshop item (`3850559443`) alongside the friends-only beta channel (`3837775887`), searching local, beta, and public cores in priority order.

Subscribe on the Steam Workshop and copy `version.dll` next to `eu4.exe` once, or extract the Windows x64 framework ZIP beside `eu4.exe` with the game closed.

## 0.5.0

- **Off-main-thread single-player simulation & lower input latency**: single-player daily simulation and local autosaves now run off the main thread, keeping map panning, zooming, hovering and clicks responsive even at speed 5, with GUI hit-list refresh before scroll dispatch.
- **Framework UI, fonts & settings overhaul**: Harmony's corner bar (`Harmony`, `Mods`, `Settings`) now appears in the in-game pause menu as well as the main menu; changing the framework UI language previews and applies immediately without restarting; added customizable game speeds 1–5; added separate **Map zoom-in center** and **Map zoom-out center** options on the **Display** page; added an **Advanced** settings page with opt-in remote control and crash-dump controls; bundled free default Simplified Chinese, Japanese, and Korean fonts while keeping the game's original bitmap fonts by default in European languages; unfocused single-line text boxes now ellipsize cleanly and scroll horizontally while editing; the `version.dll` restart notice now renders in the framework UI style.
- **Measured startup, save-load & late-game speed-ups**: faster startup through parallel DLC verification, parallel InitGame trigger profiling, and throttled loading-screen redraws; faster save loading across province shapes, country distances, flag-atlas reuse, history insertions, and token lookups; faster daily simulation hotspots, tighter presentation frame pacing, and reduced lock contention while strictly preserving vanilla game answers.
- **Major-version codename & dual Workshop channels**: shows the localized `"Constantinople"` codename (and Beta channel badge when loaded from the beta Workshop item) in the corner bar, About page, framework logs, and GitHub Release title. A single `version.dll` proxy searches local, beta, and public cores in priority order.
- **Camera, rendering & stability hardening**: deferred proxy core loading past `DllMain` via the host IAT slot; hardened Direct3D9 device reset, deferred texture uploads, in-game font-page growth, observer XMM register preservation, background save-compression synchronization on load and menu return, UI viewport clamping/input capture, and troubleshooting archive privacy; removed the separate `eu4-harmony-dump-writer.exe` helper from the framework package.
- **For mod authors**: added `eu4-harmony workshop` (`upload`, `sync-page`, `status`) backed by EU4's `steam_api64.dll` (`ISteamUGC`) for publishing EU4 mods directly through the running desktop Steam client, and matched EU4's four-part `rawVersion` in mod descriptors.

The core updates through Steam Workshop automatically on launch (with `version.dll` self-updating at startup). Manual framework downloads include the updated core, proxy and bundled fonts in the same layout as 0.4.0.

## 0.4.0

- Improved mouse-wheel map zooming: every wheel notch in a frame is accumulated, zoom steps scale multiplicatively with camera height, zooming in anchors to the cursor without drifting at minimum height, zooming out stays vertical, direction reversals take effect immediately, camera glide is frame-rate-independent, and zooming responds immediately in the single-player lobby. The settings window's **Display** page adds **Map zoom smoothing** and **Map zoom step** sliders that take effect immediately when saved.
- Fixed: native timeline playback now reconstructs history chronologically (handling same-day tag swaps and start-date events), draws historical borders instead of live owners, and refreshes country colors, borders and names without stale frames or the 200 ms color delay.
- Faster in-process returns to the main menu: leaving a session or returning from single-player setup now skips the black fade-in and residual loading screen so the map and menu appear immediately.
- Preserved the active map mode across in-game loads instead of resetting to terrain mode (falling back to the previous regular mode or political mode when leaving a temporary mode).
- Automatic proxy updates for Steam Workshop installations: when Harmony's core runs from outside the game folder and ships a newer `version.dll`, Harmony now replaces the copy in the game folder at startup and restarts the game automatically.
- Clearer startup failure messages: unsupported platforms or game builds, modified `eu4.exe` binaries and conflicting DLLs in the game folder are now identified in plain language while keeping full technical details in `core.log` and `report.txt`.
- Fixed: creating nested directories through the game's file system during startup (such as `shadercache`) now invalidates cached ancestor folder listings, preventing a startup crash when opening newly created files.
- Chinese framework messages now consistently use corner brackets (`「」`).
- For mod authors: the starter template's `AGENTS.md` now points to GitHub Releases for downloading `eu4-harmony.exe`.

The core updates through Steam Workshop as usual; on startup it will also update `version.dll` in the game folder and restart once automatically. Manual framework downloads include the updated core and proxy in the same layout as 0.3.2.

## 0.3.2

- Fixed: a safe point could run during a frame inside a day while the daily update was still in progress, allowing an extension or remote request to load a save or leave the session mid-day and crash the game after the world reset. Safe points now run only on normal frames outside a daily update, in-game loads are refused while a daily update is in progress, and leaving a session right after a day ends waits for the day's queued commands to finish first.

The core updates through Steam Workshop with no proxy replacement required; restart the game after the update. Manual framework downloads include the updated core and proxy in the same layout as 0.3.1.

## 0.3.1

- Fixed: hovering interface elements while the drawing thread was held back during a day could crash when freed embedded controls such as scrollbars remained in stale scene lists. Scene lists are now refreshed before tooltip updates.
- Fixed: crashes occurring inside Harmony's native hooks now unwind cleanly back to the game's crash handling, so Harmony writes its crash record and minidump and the game creates its crash folder instead of exiting silently.
- Fixed: troubleshooting files now include Windows Application Error events for `eu4.exe` on Windows 10 as well as Windows 11.
- The settings window's **Game speed** page is now **Display**, replacing the unlimited-frame-rate toggle with a **Frame rate limit** choice bar (`30`–`240`, your monitor's refresh rate, or `∞`). By default it follows the refresh rate of the monitor showing the game window; previous `drawing_unlimited` entries are ignored until you choose a limit again. Choosing `∞` also avoids busy-waiting while a crossing holds the drawing thread back.
- For mod authors: `eu4-harmony check` now enforces the same manifest identifier and interface fragment rules as the core at startup, `eu4-harmony test` shares the core's Lua `require` resolution and extension reload handoff, and `eu4-harmony start` checks the proxy, core and user folder consistently.

The core updates through Steam Workshop with no proxy replacement required; restart the game after the update. Manual framework downloads include the updated core and proxy in the same layout as 0.3.0.

## 0.3.0

- Harmony now saves minidumps automatically when the game crashes: before the game writes its own crash files, preserving the original exception registers, and through Windows Error Reporting when a fatal exception bypasses the game's crash handling.
- The **About** page in Harmony's settings window adds **Enable Windows crash dumps for EU4 (admin)** to set a Windows `LocalDumps` folder for `eu4.exe` after a one-time administrator prompt, without running the game as administrator.
- Troubleshooting files now include completed Harmony minidumps, recent Windows Application Error events for `eu4.exe`, and Windows minidumps matched to a logged run by process ID and creation time. Minidumps can contain process memory; nothing is uploaded automatically.
- Faster save loading: in-game loads of local plain-text saves read from memory while keeping the file open, country-distance rebuilds reuse scratch space and skip countries without source provinces, and cache completion wakes the session update wait immediately.

The core and crash-dump components update together through Steam Workshop with no proxy replacement required; restart the game after the update. Manual framework downloads now include `eu4_harmony_crash_dumps.dll` and `eu4-harmony-dump-writer.exe` in `eu4-harmony\` alongside `eu4_harmony_core.dll`; remove all three files there to return from a manual install to Workshop updates.

## 0.2.3

- Fixed: opening an army panel with attached mod elements and advancing time could end the game when a derived window used a shared native hide method. Window ordering now classifies the receiver before applying ordinary-window checks, while preserving native picker coverage and input priorities.

The core updates through Steam Workshop as usual. No Lua interface changes or proxy replacement are required for this fix; restart the game after the update.

## 0.2.2

- Fixed: creating a reformation center in a province being converted by another center now clears the old conversion references and progress, preventing stale references when the old center is removed.
- Fixed: removing color codes preserves complete UTF-8 characters, including Chinese mercenary company names when hiring armies. Names already damaged in existing saves are not restored automatically.
- Native extension windows, pop-ups and attached button areas now follow their existing window scopes and input priorities. The army attach picker can cover added button areas without covered controls intercepting its input; closing it restores access to those areas. No Lua interface changes are required.
- Fixed extension windows and button areas keep their blue backgrounds and gold borders on hover and press.
- Shorter drawing-lock holds during daily AI work reduce long gaps between submitted frames in the tested early-game view. Results vary with the game and computer; simulation throughput and interface freshness did not improve consistently.
- Troubleshooting files now include complete logs and crash dumps from all existing crash folders, with no file-size, total-size or file-count limits. Text credential redaction remains in place; collecting large archives can take more time and disk space.
- Development performance reports distinguish completed days, successful frame submissions and interface updates. Player builds contain no performance collection code.

## 0.2.1

- Merging a version PR now automatically checks the source, builds the framework and CLI packages, creates the version tag and publishes the GitHub Release. A separate manual tag push is no longer needed.
- Ordinary code merges and optional manual preparation do not publish. Existing version tags and public release attachments are never moved or overwritten.

The game runtime and the separate framework and CLI package contents are unchanged from 0.2.0. Steam Workshop upload remains a local operation.

## 0.2.0

- Version tags now publish GitHub Releases with separate Windows x64 framework and CLI packages. Framework downloads are installed and updated manually; Steam Workshop uploads remain a local operation.
- Faster startup with large mods: localisation is loaded once, replacement lookups are indexed, and trigger profile matching reuses equivalent trigger structures. The drawing thread also sleeps while it has no prepared frame during startup.
- Improved startup folder lookups when a mod includes non-ASCII filenames.
- More reliable native window and tooltip lifetimes: partial window creation is cleaned up, replaced controls retain their current bindings, and delayed tooltip drawing follows explicit ownership.
- Extension save data is retained through ironman setup saves that run before the session starts.

The large-mod startup changes were checked against the game's own results with zero differences in the tested runs. Guixu 1.254 reached the main menu in about 20 seconds instead of 31–32 seconds on the test computer; results depend on the mod and computer.

## 0.1.5

- Fixed: hovering a country's core icon could lose the map outlines of its core provinces when the drawing thread was enabled. Prepared frames now retain the temporary highlights they need.
- Fixed: with achievements outside ironman enabled, new non-ironman games now build and retain their tracked achievement list, and daily completion uses the same eligibility setting.
- Mods can use one localized text description for labels and tooltips. Managed windows, panel entries and framework controls share tooltip updates, visibility and cleanup, with the game's native presentation.
- Panel entries can use a mod's own image file, show an optional formatted number, and be hidden or disabled. The icon and the number follow the game's separate interaction rules.
- Mods can read an owned area's members and governing costs, predict the capacity added by making it a state without completing cores, and separately read live national governing capacity.
- Framework logs now rotate and clean up their own old files, summarize repeated errors, and retain a small recent-event snapshot. Records identify the run, process, thread and source; critical writes have a separate fallback.
- Troubleshooting files collect evidence within a size limit, prefer current logs and recent crashes, retain the tail of large game logs, and redact authentication fields.

To apply the proxy's new log rotation, copy the updated `version.dll` from Harmony's Workshop folder into the game folder while the game is closed. The core updates through Steam as usual.

## 0.1.4

- Fixed: an event's option text could be drawn before its initialization finished, leaving the text misaligned. The drawing thread now waits for the whole event window and its options to be initialized.

## 0.1.3

- Fixed: since 0.1.2, the picture could stop while the sound and the game's time went on, after switching country, declaring war or continuing a saved game.

## 0.1.2

- Fixed: an event's first option could show part of another window (the top bar's numbers, a shrunken panel, an empty band) and the screen could flash as the event appeared. Everything the game draws in the middle of a day now waits for the map's own drawing to finish.

## 0.1.1

- A new About page in Harmony's settings shows its version and saves the troubleshooting files to your desktop in one click: Harmony's logs, the game's logs, its last crash folders, your settings and playset, no saves. Attach that file when you report a problem.
- When the game crashes, Harmony's log now says where, so a crash can be looked into from the logs alone.

## 0.1.0

First release.

- Chinese, Japanese and Korean display correctly everywhere, with no double-byte patch or font mod.
- Return to the main menu in seconds, without restarting the game; ironman games can load another save.
- A faster game with the same rules: the map drawn on a thread of its own, shorter save pauses, a quicker start and load.
- Fixes for bugs the unmodified game still has, and for its memory leaks.
- Mods can read the game, act in it as the player does, and add buttons and windows, in Lua.
