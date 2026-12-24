// Crisp 5x7 printable ASCII (0x20..=0x7E) bitmap font atlas, fallback replacement
// box glyph, UTF-8 scalar boundary stepping, and zero-allocation text metrics.
//
// Each 5x7 glyph is packed into 35 bits of a u64:
//   row r in 0..7 occupies bits [r*5 .. r*5 + 5),
//   col c in 0..5 occupies bit (4 - c) within the 5-bit row mask (col 0 = leftmost).

import std.utf8;

pub fn glyph_width() -> i64 {
    return 5;
}

pub fn glyph_height() -> i64 {
    return 7;
}

pub fn glyph_advance(scale: i64) -> i64 {
    let s = if scale > 1 { scale } else { 1 };
    return 6 * s;
}

pub fn line_height(scale: i64) -> i64 {
    let s = if scale > 1 { scale } else { 1 };
    return 9 * s;
}

fn glyph_bitmap(code: u8) -> u64 {
    return i64(code) match {
        32 => 0u64, // ' '
        33 => 4299296900u64, // '!'
        34 => 10570u64, // '"'
        35 => 11105828170u64, // '#'
        36 => 5307322852u64, // '$'
        37 => 120853337u64, // '%'
        38 => 14584926796u64, // '&'
        39 => 8324u64, // '''
        40 => 2290360450u64, // '('
        41 => 8726317192u64, // ')'
        42 => 156718208u64, // '*'
        43 => 139432064u64, // '+'
        44 => 8730443776u64, // ','
        45 => 1015808u64, // '-'
        46 => 13287555072u64, // '.'
        47 => 17456826433u64, // '/'
        48 => 15629733422u64, // '0'
        49 => 15170933124u64, // '1'
        50 => 33831454254u64, // '2'
        51 => 32247317566u64, // '3'
        52 => 1109378609u64, // '4'
        53 => 15603923487u64, // '5'
        54 => 15621224974u64, // '6'
        55 => 8866891839u64, // '7'
        56 => 15621113390u64, // '8'
        57 => 15067498030u64, // '9'
        58 => 138416256u64, // ':'
        59 => 8728350848u64, // ';'
        60 => 2290622594u64, // '<'
        61 => 32537600u64, // '='
        62 => 8726284424u64, // '>'
        63 => 4299359790u64, // '?'
        64 => 15593036334u64, // '@'
        65 => 18857116996u64, // 'A'
        66 => 32801506878u64, // 'B'
        67 => 15620129326u64, // 'C'
        68 => 32801080894u64, // 'D'
        69 => 33840644639u64, // 'E'
        70 => 17734517279u64, // 'F'
        71 => 15621407278u64, // 'G'
        72 => 18842895921u64, // 'H'
        73 => 15170932878u64, // 'I'
        74 => 13507823687u64, // 'J'
        75 => 18879369809u64, // 'K'
        76 => 33840185872u64, // 'L'
        77 => 18842572657u64, // 'M'
        78 => 18842507057u64, // 'N'
        79 => 15621211694u64, // 'O'
        80 => 17734518334u64, // 'P'
        81 => 14585218606u64, // 'Q'
        82 => 18879563326u64, // 'R'
        83 => 15604335150u64, // 'S'
        84 => 4433514655u64, // 'T'
        85 => 15621211697u64, // 'U'
        86 => 4648912433u64, // 'V'
        87 => 19182306865u64, // 'W'
        88 => 18834663985u64, // 'X'
        89 => 4433521201u64, // 'Y'
        90 => 33831389247u64, // 'Z'
        91 => 15309480206u64, // '['
        92 => 1143087376u64, // '\\'
        93 => 15101659214u64, // ']'
        94 => 17732u64, // '^'
        95 => 33285996544u64, // '_'
        96 => 2184u64, // '`'
        97 => 16692328448u64, // 'a'
        98 => 32801094160u64, // 'b'
        99 => 15620126720u64, // 'c'
        100 => 16694950945u64, // 'd'
        101 => 15602333696u64, // 'e'
        102 => 8867750182u64, // 'f'
        103 => 15082243552u64, // 'g'
        104 => 18842450448u64, // 'h'
        105 => 15170940932u64, // 'i'
        106 => 13491050498u64, // 'j'
        107 => 20024281616u64, // 'k'
        108 => 15170932876u64, // 'l'
        109 => 18980988928u64, // 'm'
        110 => 18842449920u64, // 'n'
        111 => 15621208064u64, // 'o'
        112 => 17748772800u64, // 'p'
        113 => 1123599840u64, // 'q'
        114 => 17734327296u64, // 'r'
        115 => 32261028864u64, // 's'
        116 => 6753122568u64, // 't'
        117 => 16694952960u64, // 'u'
        118 => 4648911872u64, // 'v'
        119 => 11464655872u64, // 'w'
        120 => 18593694720u64, // 'x'
        121 => 15082243616u64, // 'y'
        122 => 33558723584u64, // 'z'
        123 => 3359903875u64, // '{'
        124 => 4433514628u64, // '|'
        125 => 25908285592u64, // '}'
        126 => 87296u64, // '~'
        _ => 33874953791u64, // fallback replacement box
    };
}

pub fn glyph_row_bits(code: u8, row: i64) -> u8 {
    if row < 0 || row >= 7 {
        return 0u8;
    }
    let bits = glyph_bitmap(code);
    return u8((bits >> u64(row * 5)) & 31u64);
}

pub fn glyph_pixel(code: u8, col: i64, row: i64) -> bool {
    if col < 0 || col >= 5 || row < 0 || row >= 7 {
        return false;
    }
    let row_bits = glyph_row_bits(code, row);
    return ((row_bits >> u8(4 - col)) & 1u8) != 0u8;
}

// Steps forward across one UTF-8 scalar starting at `start`.
// Malformed bytes advance safely by 1 byte so callers always make forward progress.
pub fn next_utf8_codepoint_end(bytes: [u8]^, start: i64) -> i64 {
    let n = bytes.len();
    if start < 0 {
        return 0;
    }
    if start >= n {
        return n;
    }
    let sc = utf8.decode(bytes, start);
    if sc.status == 1 && sc.next > start && sc.next <= n {
        return sc.next;
    }
    return start + 1;
}

// Steps backward across one UTF-8 scalar ending at `end`.
// Malformed trailing bytes step back safely by 1 byte.
pub fn prev_utf8_codepoint_start(bytes: [u8]^, end: i64) -> i64 {
    let n = bytes.len();
    if end <= 0 {
        return 0;
    }
    let clamped = if end > n { n } else { end };
    var pos = clamped - 1;
    var steps: i64 = 0;
    while pos > 0 && steps < 3 && (bytes[pos] & 192u8) == 128u8 {
        pos -= 1;
        steps += 1;
    }
    let sc = utf8.decode(bytes, pos);
    if sc.status == 1 && sc.next == clamped {
        return pos;
    }
    return clamped - 1;
}

pub fn count_codepoints(text: [u8]^) -> i64 {
    let n = text.len();
    var i: i64 = 0;
    var count: i64 = 0;
    while i < n {
        i = next_utf8_codepoint_end(text, i);
        count += 1;
    }
    return count;
}

pub fn measure_text_width(text: [u8]^, scale: i64) -> i64 {
    let count = count_codepoints(text);
    if count <= 0 {
        return 0;
    }
    return count * glyph_advance(scale);
}
