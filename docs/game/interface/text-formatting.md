# Text formatting and color removal

The common native color remover constructs an output string by scanning source bytes. It removes a single-byte color marker and its following selector, preserving the other bytes. Callers include mercenary-army creation and save-name paths; complete behavior of every caller has not been established.

## The native color remover treats every byte as a character

`0x17046a0` takes `(const std::string* source, std::string* out)` and returns `out`. It initializes an empty output, reads the source length into a signed 32-bit loop bound, and walks the string one byte at a time:

- At `0x1704704`, compare the byte with `0xa7`, the game's single-byte `§` color marker.
- If equal, advance the index twice, dropping that byte and the next byte without examining them.
- Otherwise append exactly that byte. It builds a one-byte temporary with string repetition `0x90320` (count 1), appends it with `0x932f0`, then destroys it, including its heap storage if needed.
- Return the output after the whole loop; there is no UTF-8 or legacy-escape decoding and no other formatting-code removal in this function.

In vanilla's single-byte strings this removes a color marker and its selector. In the Unicode module's game text, `0xa7` can instead be a continuation byte inside a Chinese character. The source is already decoded game text here; decoding legacy escapes again cannot repair this loss.

## Scope and the repair boundary

The native remover has eight direct callers: the calls at `0x3a8b39`, `0x411d0c`, `0x844ce0`, `0x852f9c`, `0x853482`, `0xe7c8eb`, `0xe7d3d0` and `0x151c624`. Each passes a source string in RCX and a separate output slot in RDX. Where used, RAX supplies the constructed output for a copy, move or further text operation. The call at `0x844ce0` sits in a save-name path (passing the result to the existing Unicode save-name replacement), while `0x852f9c` (`0x852f30`) and `0x853482` (`0x853030`) gray out unmet institution spread condition lines (below). The other callers' complete effects remain unknown; only mercenary hiring and institution spread formatting have been followed in full.


Hiring’s naming sequence is described in [mercenary names](../military/mercenary-names.md). Character-boundary repair and the before/after byte evidence are [separate from the native rule](../../research/mercenary-company-names.md).

## Byte-level string splitting and institution spread tooltips

Two `CString::Split` helpers scan raw bytes rather than characters and grow their output `std::vector<std::string>` through `0x1f0240`:

- **`0x17047c0`** `(const std::string* source, std::vector<std::string>* out, char delim) -> out` (106 direct callers): scans `source` with `memchr` (`0x1a35fa0`) for `delim` and always appends the trailing remainder (even when empty).
- **`0x1704940`** `(const std::string* source, std::vector<std::string>* out, const std::string* delim, int max_splits) -> out` (11 direct callers): scans `source` with `strncmp` for `delim`, stops splitting once `out->size() >= max_splits` when `max_splits > 0`, and appends the trailing remainder only when non-empty. After each match, vanilla's loop sets `i = i + delim.len()` and still executes the loop increment (`i++`), skipping the byte immediately following a matched delimiter (so consecutive delimiters are not split separately). Nine callers pass pure-ASCII delimiters (` `, `:`, `/`, `,`, `_`, `;`); the other two are inside institution spread tooltip formatting:
  - `0x854740` builds the province institution spread breakdown and passes each condition line to `0x854270`, which checks `"(§"`, `"£yes"`, and `"£no"` via `0x17061a0` and dispatches to `0x853800` (icon-prefixed lines) or `0x853030` (legacy `"(§"`-prefixed lines).
  - `0x853800` splits the line on single-byte `0xA3` (`£`) via `0x1704940`, keeps only pieces starting with `"yes "` or `"no "` (silently dropping any other piece), and passes each kept body to `0x852f30` (which grays out unmet conditions by stripping colors via `0x17046a0` and wrapping in `§g` … `§!`).
  - `0x853030` splits the line on `"(§"` (`28 A7`) via `0x1704940`, keeping pieces starting with `"RX§!)"` or `"G*§!)"`.

In the Unicode module's game text, CJK characters whose multi-byte encoding contains `0xA3` (such as `口` `E5 8F A3`, `圣` `E5 9C A3`, and `士` `E5 A3 AB`) are split mid-character by `0x1704940` inside `0x853800`: the trailing half becomes a piece without a `"yes "`/`"no "` prefix and is dropped, while the orphaned lead bytes (`E5 8F`) concatenate with `0x852f30`'s closing `§!` (`A7 21`) into a spurious UTF-8 character plus `!` (`E5 8F A7 21` → `叧!`).

`core/text/src/unicode/strings.rs` replaces both `0x17047c0` and `0x1704940`: pure-ASCII delimiters delegate straight to the original functions, while delimiters containing any byte `>= 0x80` match only on `game_text` character boundaries (both start and end of the delimiter), resume scanning immediately after the match rather than skipping an extra byte, and push pieces into `out` via `0x1f0240`.
