use crate::{RowCol, ScanCode};

/// HID Usage ID page 0x07 (keyboard/numeric) -> ScanCode.
///
/// USB boot-protocol keyboards report 6 simultaneous usage codes plus a
/// modifier byte; `usb_host::diff_report` turns a change of state into a
/// `RowCol` whose `r` is the reserved virtual row 9 and whose `c` is the raw
/// HID usage. Modifier usages (0xe0..0xe7) are handled by the caller, which
/// latches them from the LEVEL-style keydown/keyup pairs.
///
/// `shift` carries the shifted glyph of the US layout; `hold`/`alt` are unused
/// because the modifiers arrive explicitly in the report.
#[rustfmt::skip]
pub(crate) fn map_hid(code: RowCol) -> ScanCode {
    let none = || ScanCode { key: None, shift: None, hold: None, alt: None };
    match code.c {
        // letters
        0x04 => ScanCode { key: Some('a'), shift: Some('A'), hold: None, alt: None },
        0x05 => ScanCode { key: Some('b'), shift: Some('B'), hold: None, alt: None },
        0x06 => ScanCode { key: Some('c'), shift: Some('C'), hold: None, alt: None },
        0x07 => ScanCode { key: Some('d'), shift: Some('D'), hold: None, alt: None },
        0x08 => ScanCode { key: Some('e'), shift: Some('E'), hold: None, alt: None },
        0x09 => ScanCode { key: Some('f'), shift: Some('F'), hold: None, alt: None },
        0x0a => ScanCode { key: Some('g'), shift: Some('G'), hold: None, alt: None },
        0x0b => ScanCode { key: Some('h'), shift: Some('H'), hold: None, alt: None },
        0x0c => ScanCode { key: Some('i'), shift: Some('I'), hold: None, alt: None },
        0x0d => ScanCode { key: Some('j'), shift: Some('J'), hold: None, alt: None },
        0x0e => ScanCode { key: Some('k'), shift: Some('K'), hold: None, alt: None },
        0x0f => ScanCode { key: Some('l'), shift: Some('L'), hold: None, alt: None },
        0x10 => ScanCode { key: Some('m'), shift: Some('M'), hold: None, alt: None },
        0x11 => ScanCode { key: Some('n'), shift: Some('N'), hold: None, alt: None },
        0x12 => ScanCode { key: Some('o'), shift: Some('O'), hold: None, alt: None },
        0x13 => ScanCode { key: Some('p'), shift: Some('P'), hold: None, alt: None },
        0x14 => ScanCode { key: Some('q'), shift: Some('Q'), hold: None, alt: None },
        0x15 => ScanCode { key: Some('r'), shift: Some('R'), hold: None, alt: None },
        0x16 => ScanCode { key: Some('s'), shift: Some('S'), hold: None, alt: None },
        0x17 => ScanCode { key: Some('t'), shift: Some('T'), hold: None, alt: None },
        0x18 => ScanCode { key: Some('u'), shift: Some('U'), hold: None, alt: None },
        0x19 => ScanCode { key: Some('v'), shift: Some('V'), hold: None, alt: None },
        0x1a => ScanCode { key: Some('w'), shift: Some('W'), hold: None, alt: None },
        0x1b => ScanCode { key: Some('x'), shift: Some('X'), hold: None, alt: None },
        0x1c => ScanCode { key: Some('y'), shift: Some('Y'), hold: None, alt: None },
        0x1d => ScanCode { key: Some('z'), shift: Some('Z'), hold: None, alt: None },
        // digits (shifted forms are the punctuation above the number row)
        0x1e => ScanCode { key: Some('1'), shift: Some('!'), hold: None, alt: None },
        0x1f => ScanCode { key: Some('2'), shift: Some('@'), hold: None, alt: None },
        0x20 => ScanCode { key: Some('3'), shift: Some('#'), hold: None, alt: None },
        0x21 => ScanCode { key: Some('4'), shift: Some('$'), hold: None, alt: None },
        0x22 => ScanCode { key: Some('5'), shift: Some('%'), hold: None, alt: None },
        0x23 => ScanCode { key: Some('6'), shift: Some('^'), hold: None, alt: None },
        0x24 => ScanCode { key: Some('7'), shift: Some('&'), hold: None, alt: None },
        0x25 => ScanCode { key: Some('8'), shift: Some('*'), hold: None, alt: None },
        0x26 => ScanCode { key: Some('9'), shift: Some('('), hold: None, alt: None },
        0x27 => ScanCode { key: Some('0'), shift: Some(')'), hold: None, alt: None },
        // control characters. Backspace is 0x08 (the 0x7f->0x08 fixup in the
        // main key path only applies to the serial/host pipelines).
        0x28 => ScanCode { key: Some('\r'), shift: Some('\r'), hold: None, alt: None },
        0x29 => ScanCode { key: Some('\u{1b}'), shift: Some('\u{1b}'), hold: None, alt: None },
        0x2a => ScanCode { key: Some('\u{8}'),  shift: Some('\u{8}'),  hold: None, alt: None },
        0x2b => ScanCode { key: Some('\t'), shift: Some('\t'), hold: None, alt: None },
        0x2c => ScanCode { key: Some(' '),  shift: Some(' '),  hold: None, alt: None },
        // punctuation
        0x2d => ScanCode { key: Some('-'), shift: Some('_'), hold: None, alt: None },
        0x2e => ScanCode { key: Some('='), shift: Some('+'), hold: None, alt: None },
        0x2f => ScanCode { key: Some('['), shift: Some('{'), hold: None, alt: None },
        0x30 => ScanCode { key: Some(']'), shift: Some('}'), hold: None, alt: None },
        // Navigation. The IME front end implements cursor motion through the
        // arrow CHARACTERS (it matches on '↑'/'↓'/'←'/'→'), not control codes,
        // so these are mapped to those glyphs. Delete maps to 0x08 because
        // backspace is the only deletion the IME implements - 0x7f would just
        // render as a missing-glyph box.
        0x4f => ScanCode { key: Some('→'), shift: Some('→'), hold: None, alt: None },
        0x50 => ScanCode { key: Some('←'), shift: Some('←'), hold: None, alt: None },
        0x51 => ScanCode { key: Some('↓'), shift: Some('↓'), hold: None, alt: None },
        0x52 => ScanCode { key: Some('↑'), shift: Some('↑'), hold: None, alt: None },
        // F1-F4 -> 0x11..0x14: the IME's "insert prediction slot N" keys.
        0x3a => ScanCode { key: Some('\u{11}'), shift: Some('\u{11}'), hold: None, alt: None },
        0x3b => ScanCode { key: Some('\u{12}'), shift: Some('\u{12}'), hold: None, alt: None },
        0x3c => ScanCode { key: Some('\u{13}'), shift: Some('\u{13}'), hold: None, alt: None },
        0x3d => ScanCode { key: Some('\u{14}'), shift: Some('\u{14}'), hold: None, alt: None },
        // Application (0x65) and Menu (0x76) both open the gam main menu.
        0x65 | 0x76 => ScanCode { key: Some('∴'), shift: Some('∴'), hold: None, alt: None },
        // Escape (0x29) is deliberately unmapped: 0x1b is not a key the IME
        // consumes, so it would land in the input line as an unrenderable
        // glyph. Menu dismissal is reachable through '∴'.
        0x31 => ScanCode { key: Some('\\'), shift: Some('|'), hold: None, alt: None },
        0x32 => ScanCode { key: Some('#'), shift: Some('~'), hold: None, alt: None },
        0x33 => ScanCode { key: Some(';'), shift: Some(':'), hold: None, alt: None },
        0x34 => ScanCode { key: Some('\''), shift: Some('"'), hold: None, alt: None },
        0x35 => ScanCode { key: Some('`'), shift: Some('~'), hold: None, alt: None },
        0x36 => ScanCode { key: Some(','), shift: Some('<'), hold: None, alt: None },
        0x37 => ScanCode { key: Some('.'), shift: Some('>'), hold: None, alt: None },
        0x38 => ScanCode { key: Some('/'), shift: Some('?'), hold: None, alt: None },
        0x4c => ScanCode { key: Some('\u{8}'), shift: Some('\u{8}'), hold: None, alt: None },
        // Caps lock, keypad, function keys above F4 and the modifier usages
        // (0xe0..0xe7) are unmapped: modifiers are latched by the caller, and
        // the IME consumes no other control codes.
        _ => none(),
    }
}

pub(crate) fn gui_menu(gui_down: &mut bool, pressed: bool) -> Option<char> {
    let new_press = pressed && !*gui_down;
    *gui_down = pressed;
    if new_press { Some('∴') } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_menu_fires_once_per_press() {
        let mut down = false;
        assert_eq!(gui_menu(&mut down, true), Some('∴'));
        assert_eq!(gui_menu(&mut down, true), None);
        assert_eq!(gui_menu(&mut down, false), None);
        assert_eq!(gui_menu(&mut down, true), Some('∴'));
    }

    #[test]
    fn shifted_equals_and_menu_usages_are_mapped() {
        let equals = map_hid(RowCol { r: 9, c: 0x2e });
        assert_eq!(equals.key, Some('='));
        assert_eq!(equals.shift, Some('+'));
        for usage in [0x65, 0x76] {
            assert_eq!(map_hid(RowCol { r: 9, c: usage }).key, Some('∴'));
        }
    }
}
