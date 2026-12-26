//! UTF-8-aware replacements for the game's single-byte `std::string`
//! transformations:
//!
//! - **Color removal** (`0x17046a0`): skips `§` color markers as characters
//!   rather than raw `0xA7` bytes (which can be UTF-8 continuation bytes).
//! - **String splitting** (`0x17047c0` by single byte, `0x1704940` by
//!   delimiter string): delegates pure-ASCII delimiters straight to the game
//!   and matches delimiters containing bytes `>= 0x80` (such as `£` / `0xA3`
//!   or `(§` in institution spread tooltip formatting `0x853800` / `0x853030`)
//!   on `game_text` character boundaries so UTF-8 characters containing those
//!   bytes (e.g. `口` `E5 8F A3`, `圣` `E5 9C A3`) are never split mid-sequence.
//! - **Search accent folding** (`0x1704d70`): folds both single-byte
//!   Windows-1252 and UTF-8 Latin-1 (`U+00C0..=U+00FF`) accented letters in
//!   place (truncating the `std::string` when shortened) while keeping
//!   non-Latin-1 UTF-8 sequences intact.
//! - **Save file name transliteration** (`0x1705180`): transliterates
//!   Windows-1252 bytes through the game's ASCII table (`0x1c37af0`) while
//!   leaving UTF-8 sequences intact for PhysFS.
//! - **Platform UTF-8 conversion** (`0x1706010`): converts game text (mixed
//!   Windows-1252 single bytes and UTF-8 sequences) to UTF-8 for Steam and
//!   Epic Rich Presence instead of double-encoding UTF-8 bytes as Latin-1.
//! - **Ellipsis truncation** (`0x125f570` custom-nation idea labels, `0xd46e10`
//!   unit short names): truncates on `game_text` character boundaries using
//!   visible display width (ignoring `§X` color codes and keeping `£...£` icons
//!   whole) instead of slicing raw bytes at `max_len - 3`.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::points::{Function, Point};
use std::sync::atomic::{AtomicUsize, Ordering};

// ---------- color removal ----------

const REMOVE_COLORS: usize = 0x17046a0;
type Remove = unsafe extern "C" fn(*const u8, *mut u8) -> *mut u8;
static REMOVE_ORIGINAL: Function<Remove> = Function::new();

/// Removes colors, leaving all other game text byte for byte intact.
fn without_colors(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = game_text::chars(text);
    while let Some((c, range)) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.extend_from_slice(&text[range]);
        }
    }
    out
}

#[called_by_game]
unsafe extern "C" fn remove_colors(source: *const u8, out: *mut u8) -> *mut u8 {
    let text = without_colors(game_string::text(source));
    std::ptr::copy_nonoverlapping(game_string::empty().as_ptr().cast::<u8>(), out, game_string::OBJECT);
    game_string::append(out as usize, &text);
    out
}

// ---------- string splitting ----------

/// `CString::Split(out, char)` (`0x17047c0`): splits a string on a single byte
/// via `memchr`, always appending a trailing piece (even when empty).
const SPLIT_BY_CHAR: usize = 0x17047c0;
/// `CString::Split(out, delim, max_splits)` (`0x1704940`): splits a string on
/// a delimiter string via `strncmp`, stopping after `max_splits` splits when
/// `max_splits > 0`, and appending the trailing remainder only when non-empty.
/// Called by institution spread tooltip formatting (`0x853800` with `£` /
/// `0xA3`, `0x853030` with `(§` / `28 A7`).
const SPLIT_BY_STRING: usize = 0x1704940;

type SplitByChar = unsafe extern "C" fn(*const u8, *mut [usize; 3], u8) -> *mut [usize; 3];
type SplitByString = unsafe extern "C" fn(*const u8, *mut [usize; 3], *const u8, i32) -> *mut [usize; 3];

static SPLIT_BY_CHAR_ORIGINAL: Function<SplitByChar> = Function::new();
static SPLIT_BY_STRING_ORIGINAL: Function<SplitByString> = Function::new();

/// Whether `end` lies on a `game_text` character boundary starting from
/// character boundary `pos` (`pos <= end <= text.len()`).
fn ends_on_char_boundary(text: &[u8], pos: usize, end: usize) -> bool {
    let mut cursor = pos;
    while cursor < end {
        let len = game_text::len_at(text, cursor);
        if len == 0 {
            return false;
        }
        cursor += len;
    }
    cursor == end
}

/// Splits `text` on single-byte `delim` only where `delim` stands as a
/// standalone 1-byte `game_text` character, matching `0x17047c0`'s semantics
/// (always producing a trailing piece).
fn split_game_text_by_char(text: &[u8], delim: u8) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut pos = 0usize;
    while pos < text.len() {
        let len = game_text::len_at(text, pos);
        if len == 0 {
            break;
        }
        if len == 1 && text[pos] == delim {
            parts.push(&text[start..pos]);
            start = pos + 1;
        }
        pos += len;
    }
    parts.push(&text[start..]);
    parts
}

/// Splits `text` on `delim` only at `game_text` character boundaries (both
/// start and end of the matched delimiter), matching `0x1704940`'s cap and
/// remainder rules (`max_splits > 0` caps splits; trailing remainder is
/// appended only if non-empty). Unlike vanilla `0x1704940` — whose loop
/// increments `i` by one extra byte after each match (`i += delim.len() + 1`),
/// skipping an adjacent delimiter — this resumes at `end` so consecutive
/// delimiters split cleanly and scanning never lands mid-character.
fn split_game_text_by_string<'a>(text: &'a [u8], delim: &[u8], max_splits: i32) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    if delim.is_empty() {
        if !text.is_empty() {
            parts.push(text);
        }
        return parts;
    }
    let mut start = 0usize;
    let mut pos = 0usize;
    while pos + delim.len() <= text.len() {
        if text[pos..].starts_with(delim) {
            let end = pos + delim.len();
            if ends_on_char_boundary(text, pos, end) {
                parts.push(&text[start..pos]);
                start = end;
                pos = end;
                if max_splits > 0 && parts.len() >= max_splits as usize {
                    break;
                }
                continue;
            }
        }
        let len = game_text::len_at(text, pos);
        if len == 0 {
            break;
        }
        pos += len;
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

#[called_by_game]
unsafe extern "C" fn split_by_char(source: *const u8, out: *mut [usize; 3], delim: u8) -> *mut [usize; 3] {
    if delim < 0x80 {
        return SPLIT_BY_CHAR_ORIGINAL.get()(source, out, delim);
    }
    out.write([0, 0, 0]);
    for part in split_game_text_by_char(game_string::text(source), delim) {
        game_string::push_to_vector(out as usize, part);
    }
    out
}

#[called_by_game]
unsafe extern "C" fn split_by_string(source: *const u8, out: *mut [usize; 3], delim: *const u8, max_splits: i32) -> *mut [usize; 3] {
    let delim_bytes = game_string::text(delim);
    if !delim_bytes.iter().any(|&b| b >= 0x80) {
        return SPLIT_BY_STRING_ORIGINAL.get()(source, out, delim, max_splits);
    }
    out.write([0, 0, 0]);
    for part in split_game_text_by_string(game_string::text(source), delim_bytes, max_splits) {
        game_string::push_to_vector(out as usize, part);
    }
    out
}

// ---------- search accent folding ----------

const FOLD: usize = 0x1704d70;
type Fold = unsafe extern "C" fn(*mut u8);
static FOLD_ORIGINAL: Function<Fold> = Function::new();

/// The ASCII letter the game folds a Windows-1252 letter from 0xC0 up to.
fn folded(byte: u8) -> u8 {
    match byte {
        0xc0..=0xc6 => b'A',
        0xc7 => b'C',
        0xc8..=0xcb => b'E',
        0xcc..=0xcf => b'I',
        0xd0 => b'D',
        0xd1 => b'N',
        0xd2..=0xd6 | 0xd8 => b'O',
        0xd9..=0xdc => b'U',
        0xdd => b'Y',
        0xde => b't',
        0xdf => b's',
        0xe0..=0xe6 => b'a',
        0xe7 => b'c',
        0xe8..=0xeb => b'e',
        0xec..=0xef => b'i',
        0xf0 => b'd',
        0xf1 => b'n',
        0xf2..=0xf6 | 0xf8 => b'o',
        0xf9..=0xfc => b'u',
        0xfd | 0xff => b'y',
        0xfe => b't',
        other => other,
    }
}

/// Folds accented Latin-1 letters (both single-byte Windows-1252 and UTF-8
/// `U+00C0..=U+00FF`) to ASCII in place, returning the new byte length
/// (`<= text.len()`). Non-Latin-1 UTF-8 sequences (such as CJK) stay intact.
pub(super) fn fold(text: &mut [u8]) -> usize {
    let mut read = 0;
    let mut write = 0;
    while read < text.len() {
        let (c, len) = game_text::char_at(&text[read..]);
        let cp = c as u32;
        if (0xc0..=0xff).contains(&cp) {
            let ascii = folded(cp as u8);
            if ascii < 0x80 {
                text[write] = ascii;
                write += 1;
                read += len;
                continue;
            }
        }
        if write != read {
            text.copy_within(read..read + len, write);
        }
        write += len;
        read += len;
    }
    write
}

#[called_by_game]
unsafe extern "C" fn fold_string(string: *mut u8) {
    let text = game_string::text_mut(string);
    let old_len = text.len();
    let new_len = fold(text);
    if new_len != old_len {
        game_string::truncate(string, new_len);
    }
}

// ---------- save name transliteration ----------

const TRANSLITERATE: usize = 0x1705180;
const TABLE: usize = 0x1c37af0;

type Transliterate = unsafe extern "C" fn(*mut u8);

static TRANSLITERATE_ORIGINAL: Function<Transliterate> = Function::new();
static TABLE_AT: AtomicUsize = AtomicUsize::new(0);

/// The ASCII byte the game gives a Windows-1252 byte from 0x80 up.
fn ascii(byte: u8, table: &[u8; 128]) -> u8 {
    match byte {
        0xfe => b't',
        0xde => b'T',
        0xd0 => b'D',
        0xf0 => b'd',
        _ => table[(byte - 0x80) as usize],
    }
}

/// Transliterates `name` in place, keeping its length.
fn transliterate(name: &mut [u8], table: &[u8; 128]) {
    game_text::map_single_bytes(name, |byte| if byte >= 0x80 { ascii(byte, table) } else { byte });
}

#[called_by_game]
unsafe extern "C" fn transliterate_string(string: *mut u8) {
    let table = &*(TABLE_AT.load(Ordering::Acquire) as *const [u8; 128]);
    transliterate(game_string::text_mut(string), table);
}

// ---------- platform UTF-8 conversion ----------

const TO_UTF8: usize = 0x1706010;
type ToUtf8 = unsafe extern "C" fn(*mut u8, *const u8) -> *mut u8;
static TO_UTF8_ORIGINAL: Function<ToUtf8> = Function::new();

#[called_by_game]
unsafe extern "C" fn to_utf8(out: *mut u8, source: *const u8) -> *mut u8 {
    let utf8 = game_text::to_utf8(game_string::text(source));
    game_string::construct(out, utf8.as_bytes());
    out
}

// ---------- ellipsis truncation ----------

/// Custom-nation idea modifier label formatter (`0x125f570`): formats
/// `<modifier>: <value>` via `0x8e7e80` and truncates the name before the last
/// `:` when its byte offset exceeds `max_len` (27 in the main list, 45 in the
/// picker, 999 in tooltips).
const CUSTOM_IDEA_LABEL: usize = 0x125f570;
const CUSTOM_IDEA_TRUNCATE_CHECK: usize = 0x125f73a;
type CustomIdeaLabel = unsafe extern "C" fn(*mut u8, *const u8, i32, i32) -> *mut u8;
static CUSTOM_IDEA_LABEL_ORIGINAL: Function<CustomIdeaLabel> = Function::new();

/// `CUnit::GetShortName` (`0xd46e10`, vtable `+0x48` on armies and navies):
/// copies the unit name at `+0x148` and truncates raw bytes at `max_len - 3`
/// plus `"..."` when `max_len >= 3` and the byte length exceeds `max_len`.
const UNIT_SHORT_NAME: usize = 0xd46e10;
const UNIT_SHORT_NAME_CHECK: usize = 0xd46e28;
type UnitShortName = unsafe extern "C" fn(*const u8, *mut u8, i32) -> *mut u8;
static UNIT_SHORT_NAME_ORIGINAL: Function<UnitShortName> = Function::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Visible,
    ColorSet,
    ColorReset,
}

/// Whether `c` occupies roughly two narrow columns in UI text.
fn is_wide(c: char) -> bool {
    game_text::is_cjk(c) || matches!(c as u32, 0xff01..=0xff60 | 0xffe0..=0xffe6)
}

/// Reads the next atomic display token from `bytes`: `(byte_len, columns, kind)`.
/// Keeps `§X` color codes (0 columns) and `£name£` icons (2 columns) intact so
/// truncation never splits inside a formatting escape or multi-byte character.
fn next_token(bytes: &[u8]) -> Option<(usize, usize, TokenKind)> {
    if bytes.is_empty() {
        return None;
    }
    let (c, len) = game_text::char_at(bytes);
    if len == 0 {
        return None;
    }
    match c {
        '§' => {
            let next_len = game_text::len_at(bytes, len);
            let resets = next_len == 1 && bytes.get(len) == Some(&b'!');
            Some((len + next_len, 0, if resets { TokenKind::ColorReset } else { TokenKind::ColorSet }))
        }
        '£' => {
            let mut at = len;
            while at < bytes.len() {
                let (ic, ilen) = game_text::char_at(&bytes[at..]);
                if ilen == 0 || !(ic.is_ascii_alphanumeric() || matches!(ic, '_' | '|')) {
                    break;
                }
                at += ilen;
            }
            at += game_text::len_at(bytes, at);
            Some((at, 2, TokenKind::Visible))
        }
        _ => Some((len, if is_wide(c) { 2 } else { 1 }, TokenKind::Visible)),
    }
}

/// Truncates `text` to at most `max_columns` visible columns on a `game_text`
/// token boundary, appending `"..."` (and closing an active color code with
/// `§!` if the dropped tail contained a reset). Returns `None` when `text`
/// already fits.
fn ellipsize_game_text(text: &[u8], max_columns: usize) -> Option<Vec<u8>> {
    let mut total_columns = 0usize;
    let mut at = 0usize;
    while let Some((len, cols, _)) = next_token(&text[at..]) {
        total_columns = total_columns.saturating_add(cols);
        at += len;
    }
    if total_columns <= max_columns {
        return None;
    }

    let limit = max_columns.saturating_sub(3);
    let mut used = 0usize;
    let mut cut = 0usize;
    let mut open_color = false;
    let mut cur_open_color = false;
    let mut pos = 0usize;
    while let Some((len, cols, kind)) = next_token(&text[pos..]) {
        match kind {
            TokenKind::ColorSet => {
                cur_open_color = true;
                pos += len;
            }
            TokenKind::ColorReset => {
                cur_open_color = false;
                pos += len;
            }
            TokenKind::Visible => {
                if used + cols > limit {
                    break;
                }
                used += cols;
                pos += len;
                cut = pos;
                open_color = cur_open_color;
            }
        }
    }

    let mut dropped_has_reset = false;
    let mut tail = cut;
    while let Some((len, _, kind)) = next_token(&text[tail..]) {
        if kind == TokenKind::ColorReset {
            dropped_has_reset = true;
            break;
        }
        tail += len;
    }

    let mut out = Vec::with_capacity(cut + 5);
    out.extend_from_slice(&text[..cut]);
    out.extend_from_slice(b"...");
    if open_color && dropped_has_reset {
        out.extend_from_slice(b"\xa7!");
    }
    Some(out)
}

/// Truncates the modifier name before the last `:` in a formatted custom-nation
/// idea label when `max_columns >= 3` and its visible width exceeds `max_columns`.
fn truncate_idea_label(text: &[u8], max_columns: i32) -> Option<Vec<u8>> {
    if max_columns < 3 {
        return None;
    }
    let colon = text.iter().rposition(|&b| b == b':')?;
    let mut out = ellipsize_game_text(&text[..colon], max_columns as usize)?;
    out.extend_from_slice(&text[colon..]);
    Some(out)
}

/// Truncates a unit short name when `max_columns >= 3` and its visible width
/// exceeds `max_columns`.
fn truncate_unit_name(text: &[u8], max_columns: i32) -> Option<Vec<u8>> {
    if max_columns < 3 {
        return None;
    }
    ellipsize_game_text(text, max_columns as usize)
}

#[called_by_game]
unsafe extern "C" fn custom_idea_label(out: *mut u8, idea: *const u8, level: i32, max_len: i32) -> *mut u8 {
    // Let the game format the full modifier text without byte-slicing it.
    let result = CUSTOM_IDEA_LABEL_ORIGINAL.get()(out, idea, level, i32::MAX);
    if let Some(shortened) = truncate_idea_label(game_string::text(result), max_len) {
        game_string::assign(result, &shortened);
    }
    result
}

#[called_by_game]
unsafe extern "C" fn unit_short_name(unit: *const u8, out: *mut u8, max_len: i32) -> *mut u8 {
    let result = UNIT_SHORT_NAME_ORIGINAL.get()(unit, out, i32::MAX);
    if let Some(shortened) = truncate_unit_name(game_string::text(result), max_len) {
        game_string::assign(result, &shortened);
    }
    result
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            REMOVE_COLORS,
            "48 89 5c 24 08 48 89 6c 24 18 48 89 54 24 10 56 57 41 56",
            "remove colors from game text",
            remove_colors as Remove,
            &REMOVE_ORIGINAL,
        ),
        Point::replace(
            SPLIT_BY_CHAR,
            "48 89 5c 24 08 48 89 6c 24 18 48 89 74 24 20 48 89 54 24 10 57 41 54 41 55 41 56 41 57 48 83 ec 50 45 0f be e0",
            "split game text by single byte",
            split_by_char as SplitByChar,
            &SPLIT_BY_CHAR_ORIGINAL,
        ),
        Point::replace(
            SPLIT_BY_STRING,
            "48 89 5c 24 08 48 89 6c 24 18 48 89 74 24 20 48 89 54 24 10 57 41 54 41 55 41 56 41 57 48 83 ec 50 45 8b f9",
            "split game text by delimiter string",
            split_by_string as SplitByString,
            &SPLIT_BY_STRING_ORIGINAL,
        ),
        Point::replace(FOLD, "8b 41 10 85 c0 0f 84 7a 02 00 00 45 33 c0 44 8b", "search accent fold", fold_string as Fold, &FOLD_ORIGINAL),
        Point::replace(
            TRANSLITERATE,
            "8b 41 10 85 c0 0f 84 0c 01 00 00 45 33 c0 4c 8d",
            "save name to ASCII",
            transliterate_string as Transliterate,
            &TRANSLITERATE_ORIGINAL,
        ),
        Point::keep(TABLE, "3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f 3f", "ASCII table for bytes from 0x80").recorded(&TABLE_AT),
        Point::replace(
            TO_UTF8,
            "48 8b c4 48 89 58 08 48 89 68 10 48 89 70 18 57 48 83 ec 40",
            "game text to UTF-8 for platform rich presence",
            to_utf8 as ToUtf8,
            &TO_UTF8_ORIGINAL,
        ),
        Point::replace(
            CUSTOM_IDEA_LABEL,
            "48 89 5c 24 18 44 89 4c 24 20 48 89 4c 24 08 55 56 57 41 54 41 55 41 56",
            "custom-nation idea modifier label",
            custom_idea_label as CustomIdeaLabel,
            &CUSTOM_IDEA_LABEL_ORIGINAL,
        ),
        Point::keep(CUSTOM_IDEA_TRUNCATE_CHECK, "8b 85 38 01 00 00 3b d8 0f 8e 19 03 00 00", "custom-nation idea label length check"),
        Point::replace(
            UNIT_SHORT_NAME,
            "48 8b c4 48 89 58 08 48 89 50 10 57 48 83 ec 70 48 8b da 33 ff 89 78 a8",
            "unit short name",
            unit_short_name as UnitShortName,
            &UNIT_SHORT_NAME_ORIGINAL,
        ),
        Point::keep(UNIT_SHORT_NAME_CHECK, "44 39 81 58 01 00 00 0f 8e 31 01 00 00", "unit short name length check"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mercenary_name_keeps_its_color_marker_continuation_byte() {
        let name = game_text::from_str("大佣兵团");
        assert_eq!(without_colors(&name), name);
        assert_eq!(without_colors(&game_text::from_str("§Y大佣兵团§!")), name);
    }

    #[test]
    fn removes_only_colors_and_preserves_other_game_text_bytes() {
        for text in ["自由佣兵团", "§RGröße · £gold£ ¤ @FRA $X§!", "§Y日本語 한국어 \u{207c0}§!", "é …", ""] {
            let input = game_text::from_str(text);
            let expected = game_text::from_str(&text.replace("§R", "").replace("§Y", "").replace("§!", ""));
            assert_eq!(without_colors(&input), expected);
        }
        assert_eq!(without_colors(b"a\xa7Rb\xa7"), b"ab");
        assert_eq!(without_colors(b"\xa7R\xa7Y\xa7!"), b"");
    }

    #[test]
    fn folds_1252_and_utf8_latin1_letters_while_keeping_other_utf8_whole() {
        assert_eq!(fold(&mut []), 0);

        let mut text = b"\xc9cole \xe9t\xe9 ".to_vec();
        text.extend_from_slice("中席".as_bytes());
        let len = fold(&mut text);
        text.truncate(len);
        let mut expected = b"Ecole ete ".to_vec();
        expected.extend_from_slice("中席".as_bytes());
        assert_eq!(text, expected);

        let mut utf8 = "Grönhörn ÉÖÞßÿ × ÷ 中席".as_bytes().to_vec();
        let utf8_len = fold(&mut utf8);
        utf8.truncate(utf8_len);
        assert_eq!(utf8, "Gronhorn EOtsy × ÷ 中席".as_bytes());

        // Mixed raw Windows-1252 + UTF-8 in one slice.
        let mut mixed = [b"\xe9".as_slice(), "ö中".as_bytes()].concat();
        let mixed_len = fold(&mut mixed);
        mixed.truncate(mixed_len);
        assert_eq!(mixed, "eo中".as_bytes());

        // Inline (SSO, capacity = 15) `std::string` truncation via `fold_string`.
        let mut sso = game_string::empty();
        let sso_ptr = sso.as_mut_ptr().cast::<u8>();
        unsafe {
            game_string::set_inline(sso_ptr, "Grönhörn".as_bytes());
            fold_string(sso_ptr);
            assert_eq!(game_string::text(sso_ptr), b"Gronhorn");
            assert_eq!(*sso_ptr.add(8), 0);
        }

        // Heap-backed (`capacity >= 16`) `std::string` truncation via `fold_string`.
        let mut heap_buf = "Grönhörn Österreich 中席\0".as_bytes().to_vec();
        let heap_len = heap_buf.len() - 1;
        let mut heap_str = [0usize; game_string::OBJECT / 8];
        heap_str[0] = heap_buf.as_mut_ptr() as usize;
        heap_str[game_string::SIZE / 8] = heap_len;
        heap_str[game_string::CAPACITY / 8] = heap_buf.capacity() - 1;
        let heap_ptr = heap_str.as_mut_ptr().cast::<u8>();
        unsafe {
            fold_string(heap_ptr);
            assert_eq!(game_string::text(heap_ptr), "Gronhorn Osterreich 中席".as_bytes());
            assert_eq!(heap_buf[game_string::text(heap_ptr).len()], 0);
        }
    }

    #[test]
    fn keeps_utf8_and_turns_1252_to_ascii() {
        let mut table = [b'?'; 128];
        table[0xe9 - 0x80] = b'e';
        let mut name = b"Caf\xe9 \xfe".to_vec();
        name.extend_from_slice("中国".as_bytes());
        transliterate(&mut name, &table);
        let mut expected = b"Cafe t".to_vec();
        expected.extend_from_slice("中国".as_bytes());
        assert_eq!(name, expected);
    }

    #[test]
    fn converts_game_text_for_rich_presence_to_utf8_without_double_encoding_or_truncation() {
        for text in ["明", "大明皇帝", "Île-de-France · 巴黎", "Österreich — “Wien”…", "日本語 한국어", "Main Menu", ""] {
            let encoded = game_text::from_str(text);
            assert_eq!(game_text::to_utf8(&encoded), text);
        }
    }

    #[test]
    fn custom_idea_label_ignores_color_codes_and_truncates_on_char_boundaries() {
        // Color-sorting mod prefixes 10 bytes of color codes (`§D§!§M§!§V`) before
        // modifier names; visible width of 侵略扩张影响 is 12 <= 27, so it stays intact.
        let colored = game_text::from_str("§D§!§M§!§V侵略扩张影响§!: §G-5.0%§!");
        assert_eq!(truncate_idea_label(&colored, 27), None);

        // Long CJK modifier exceeding 27 columns truncates cleanly on a character
        // boundary (12 CJK chars = 24 columns = 27 - 3) and restores color reset.
        let long_colored = game_text::from_str("§D§!§M§!§V一二三四五六七八九十甲乙丙丁§!: §G+5.0%§!");
        let truncated = truncate_idea_label(&long_colored, 27).unwrap();
        assert_eq!(game_text::to_utf8(&truncated), "§D§!§M§!§V一二三四五六七八九十甲乙...§!: §G+5.0%§!");

        // Plain ASCII matches vanilla byte-for-byte.
        let ascii = game_text::from_str("Diplomatic Reputation Gain Modifier: §G+1.00§!");
        let truncated_ascii = truncate_idea_label(&ascii, 27).unwrap();
        assert_eq!(game_text::to_utf8(&truncated_ascii), "Diplomatic Reputation Ga...: §G+1.00§!");

        // Short ASCII, missing colon, or max_columns < 3 stays untouched.
        assert_eq!(truncate_idea_label(&game_text::from_str("Discipline: §G+2.5%§!"), 27), None);
        assert_eq!(truncate_idea_label(&game_text::from_str("No colon here at all whatsoever"), 10), None);
        for small in [-5, 0, 1, 2] {
            assert_eq!(truncate_idea_label(&game_text::from_str("ABCDEFGH: +1"), small), None);
        }
        assert_eq!(game_text::to_utf8(&truncate_idea_label(&game_text::from_str("ABCDEFGH: +1"), 3).unwrap()), "...: +1");
    }

    #[test]
    fn unit_short_name_truncates_on_char_boundaries_without_splitting_utf8() {
        let name = game_text::from_str("大明皇家禁卫第一军团");
        assert_eq!(truncate_unit_name(&name, 20), None);
        let shortened = truncate_unit_name(&name, 15).unwrap();
        // 15 - 3 = 12 columns = 6 CJK characters.
        assert_eq!(game_text::to_utf8(&shortened), "大明皇家禁卫...");
        // max_len < 3 matches vanilla: no truncation.
        assert_eq!(truncate_unit_name(&name, 2), None);
        // Mixed ASCII and CJK never splits a multi-byte character.
        let mixed = game_text::from_str("1st 皇家禁卫军团");
        let shortened_mixed = truncate_unit_name(&mixed, 12).unwrap();
        // limit = 9: "1st " (4) + "皇家" (4) = 8 <= 9; adding "禁" (2) would be 10 > 9.
        assert_eq!(game_text::to_utf8(&shortened_mixed), "1st 皇家...");
    }

    #[test]
    fn ellipsis_truncation_handles_formatting_and_encoding_edge_cases() {
        // Dangling `§` at the end of a string never panics or loops.
        assert_eq!(truncate_unit_name(&game_text::from_str("abc§"), 4), None);
        assert_eq!(game_text::to_utf8(&truncate_unit_name(&game_text::from_str("abcdef§"), 5).unwrap()), "ab...");

        // `§!` right at the cut boundary closes the active color before `:`.
        let reset_at_cut = game_text::from_str("§Yabc§!defgh: +1");
        assert_eq!(game_text::to_utf8(&truncate_idea_label(&reset_at_cut, 6).unwrap()), "§Yabc...§!: +1");

        // Consecutive color codes cut mid-span preserve active color and restore reset.
        let multi_color = game_text::from_str("§R§G§Y测试甲乙丙丁§!: +5%");
        assert_eq!(game_text::to_utf8(&truncate_idea_label(&multi_color, 9).unwrap()), "§R§G§Y测试甲...§!: +5%");

        // `£icon£` stays atomic when straddling the cut boundary.
        let with_icon = game_text::from_str("AB£icon_tax£CDEF");
        // limit = 6 - 3 = 3: "AB" (2) fits, `£icon_tax£` (2) would make 4 > 3.
        assert_eq!(game_text::to_utf8(&truncate_unit_name(&with_icon, 6).unwrap()), "AB...");
        // limit = 7 - 3 = 4: "AB£icon_tax£" (4) fits intact.
        assert_eq!(game_text::to_utf8(&truncate_unit_name(&with_icon, 7).unwrap()), "AB£icon_tax£...");

        // Mixed Windows-1252 single bytes (`—`, `…`, `“`) + UTF-8 and fullwidth punctuation.
        let mixed = game_text::from_str("“大明”——（禁卫军）…");
        // limit = 12 - 3 = 9: “ (1) + 大 (2) + 明 (2) + ” (1) + — (1) + — (1) = 8; adding （ (2) would be 10 > 9.
        assert_eq!(game_text::to_utf8(&truncate_unit_name(&mixed, 12).unwrap()), "“大明”——...");

        // Multiple colons in idea label split at the last `:`.
        let multi_colon = game_text::from_str("A: 侵略扩张影响测试长度超限: +5%");
        let cut = truncate_idea_label(&multi_colon, 13).unwrap();
        // limit = 10: "A: " (3) + "侵略扩" (6) = 9 <= 10.
        assert_eq!(game_text::to_utf8(&cut), "A: 侵略扩...: +5%");
    }

    #[test]
    fn split_by_string_keeps_utf8_chars_containing_0xa3_and_0xa7_intact() {
        // Issue #496: `口` (U+53E3 = E5 8F A3) and `圣` (U+5723 = E5 9C A3) both
        // carry 0xA3 (`£`) as their third UTF-8 byte. Splitting an institution
        // spread tooltip line on `£` must only split on standalone `£` markers.
        assert!("口".as_bytes().contains(&0xa3));
        assert!("圣".as_bytes().contains(&0xa3));
        let port = game_text::from_str("£no 是港口或首都，且属于拥有新大陆殖民领的国家");
        let parts = split_game_text_by_string(&port, b"\xa3", 0);
        let decoded: Vec<String> = parts.into_iter().map(game_text::to_utf8).collect();
        assert_eq!(decoded, vec!["", "no 是港口或首都，且属于拥有新大陆殖民领的国家"]);

        let multi = game_text::from_str("£yes 相邻港口£no 省份信仰是新教、圣公宗或改革宗");
        let multi_parts: Vec<String> = split_game_text_by_string(&multi, b"\xa3", 0).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(multi_parts, vec!["", "yes 相邻港口", "no 省份信仰是新教、圣公宗或改革宗"]);

        // Legacy `(§` delimiter (`0x853030`) splits only on real `(§` sequences,
        // ignoring `0xA7` inside CJK characters like `大` (E5 A4 A7).
        let legacy = game_text::from_str("(§RX§!)大明港口(§G*§!)圣公宗");
        let legacy_parts: Vec<String> = split_game_text_by_string(&legacy, b"(\xa7", 0).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(legacy_parts, vec!["", "RX§!)大明港口", "G*§!)圣公宗"]);

        // Single-byte Windows-1252 lead-byte delimiter (0xE5 = `å`) must not
        // split a 3-byte UTF-8 character starting with 0xE5 (`口` = E5 8F A3).
        let lead_collision = game_text::from_str("å口å");
        let lead_parts: Vec<String> = split_game_text_by_string(&lead_collision, b"\xe5", 0).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(lead_parts, vec!["", "口"]);

        // Empty input, trailing delimiter, consecutive delimiters, negative or
        // boundary `max_splits`, and empty delimiter.
        assert!(split_game_text_by_string(b"", b"\xa3", 0).is_empty());
        assert_eq!(split_game_text_by_string(b"foo\xa3", b"\xa3", 0), vec![b"foo".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3\xa3b", b"\xa3", 0), vec![b"a".as_slice(), b"".as_slice(), b"b".as_slice()]);
        assert_eq!(split_game_text_by_string(b"\xa3\xa3", b"\xa3", 0), vec![b"".as_slice(), b"".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3b\xa3c\xa3d", b"\xa3", 2), vec![b"a".as_slice(), b"b".as_slice(), b"c\xa3d".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3b\xa3", b"\xa3", 2), vec![b"a".as_slice(), b"b".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3b\xa3", b"\xa3", 1), vec![b"a".as_slice(), b"b\xa3".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3b\xa3c", b"\xa3", -1), vec![b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]);
        assert_eq!(split_game_text_by_string(b"a\xa3b\xa3c", b"\xa3", i32::MIN), vec![b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]);
        assert!(split_game_text_by_string(b"", b"", 0).is_empty());
        assert_eq!(split_game_text_by_string(b"abc", b"", 0), vec![b"abc".as_slice()]);

        // Multi-byte delimiters that only match a prefix of a UTF-8 sequence
        // are rejected by `ends_on_char_boundary`, while full UTF-8 delimiters work.
        let paren_port = game_text::from_str("(口");
        assert_eq!(split_game_text_by_string(&paren_port, b"(\xe5", 0), vec![paren_port.as_slice()]);
        assert_eq!(split_game_text_by_string("口".as_bytes(), b"\xe5\x8f", 0), vec!["口".as_bytes()]);
        let utf8_delim = game_text::from_str("新教、圣公宗、改革宗");
        let utf8_parts: Vec<String> = split_game_text_by_string(&utf8_delim, "、".as_bytes(), 0).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(utf8_parts, vec!["新教", "圣公宗", "改革宗"]);

        // 2-byte (`\xc3\xa3` = U+00E3) and 4-byte (`\xf0\xa0\x80\xa3` = U+20023)
        // UTF-8 sequences containing 0xA3 stay intact, while a truncated sequence
        // (`\xe5\xa3`) falls back to Windows-1252 single bytes and splits on 0xA3.
        let two_and_four = [b"\xc3\xa3".as_slice(), "\u{20023}".as_bytes(), b"\xa3ok"].concat();
        assert_eq!(
            split_game_text_by_string(&two_and_four, b"\xa3", 0),
            vec![[b"\xc3\xa3".as_slice(), "\u{20023}".as_bytes()].concat().as_slice(), b"ok".as_slice()]
        );
        assert_eq!(split_game_text_by_string(b"\xe5\xa3ok", b"\xa3", 0), vec![b"\xe5".as_slice(), b"ok".as_slice()]);
    }

    #[test]
    fn split_by_char_respects_char_boundaries_and_keeps_trailing_piece() {
        let port = game_text::from_str("£no 是港口或首都");
        let decoded: Vec<String> = split_game_text_by_char(&port, 0xa3).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(decoded, vec!["", "no 是港口或首都"]);

        // Lead-byte delimiter (0xE5 = `å`) does not match inside `口` (E5 8F A3).
        let lead = game_text::from_str("å口å");
        let lead_decoded: Vec<String> = split_game_text_by_char(&lead, 0xe5).into_iter().map(game_text::to_utf8).collect();
        assert_eq!(lead_decoded, vec!["", "口", ""]);

        // Empty input, trailing delimiter, consecutive delimiters, 2/4-byte UTF-8,
        // and truncated-UTF-8 fallback match `0x17047c0` (always pushes remainder).
        assert_eq!(split_game_text_by_char(b"", 0xa3), vec![b"".as_slice()]);
        assert_eq!(split_game_text_by_char(b"foo\xa3", 0xa3), vec![b"foo".as_slice(), b"".as_slice()]);
        assert_eq!(split_game_text_by_char(b"a\xa3\xa3b", 0xa3), vec![b"a".as_slice(), b"".as_slice(), b"b".as_slice()]);
        assert_eq!(split_game_text_by_char(b"\xa3\xa3", 0xa3), vec![b"".as_slice(), b"".as_slice(), b"".as_slice()]);
        let two_and_four = [b"\xc3\xa3".as_slice(), "\u{20023}".as_bytes(), b"\xa3ok"].concat();
        assert_eq!(split_game_text_by_char(&two_and_four, 0xa3), vec![[b"\xc3\xa3".as_slice(), "\u{20023}".as_bytes()].concat().as_slice(), b"ok".as_slice()]);
        assert_eq!(split_game_text_by_char(b"\xe5\xa3ok", 0xa3), vec![b"\xe5".as_slice(), b"ok".as_slice()]);
    }
}
