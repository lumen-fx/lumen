//! Text to a QR symbol.
//!
//! The text is encoded the way the web half's encoder encodes it, so one
//! value gives one symbol on every target: a single segment in the densest
//! mode every character fits (numeric, then alphanumeric, then the text's
//! UTF-8 bytes), at the smallest version that holds it, at the error
//! correction level asked for. The level is never raised on the symbol's
//! behalf, and no ECI header is written: readers take bytes as UTF-8.

use qrcode::bits::Bits;
use qrcode::canvas::{Canvas, MaskPattern};
use qrcode::types::{Color, EcLevel, QrError, Version};

/// How much of the symbol can be damaged and still read, as the
/// `error-correction` attribute names it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Level {
    /// About 7 percent.
    Low,
    /// About 15 percent, the default.
    #[default]
    Medium,
    /// About 25 percent.
    Quartile,
    /// About 30 percent.
    High,
}

impl Level {
    /// The level an `error-correction` attribute names: `L`, `M`, `Q` or
    /// `H`, in either case. Anything else is the default.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "L" | "l" => Self::Low,
            "Q" | "q" => Self::Quartile,
            "H" | "h" => Self::High,
            _ => Self::Medium,
        }
    }

    fn ec(self) -> EcLevel {
        match self {
            Self::Low => EcLevel::L,
            Self::Medium => EcLevel::M,
            Self::Quartile => EcLevel::Q,
            Self::High => EcLevel::H,
        }
    }
}

/// One QR symbol: which modules are dark, row by row, without the quiet
/// zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    /// Modules per side.
    pub size: usize,
    /// `size * size` modules, row-major, `true` for dark.
    pub dark: Vec<bool>,
}

impl Symbol {
    /// Whether the module at column `x`, row `y` is dark.
    #[must_use]
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.dark[y * self.size + x]
    }

    /// Each row's horizontal runs of dark modules, as `(row, first column,
    /// length)`: what the painter fills, one rectangle per run. Read
    /// straight off the modules, so walking them allocates nothing.
    pub fn runs(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        Runs {
            symbol: self,
            row: 0,
            col: 0,
        }
    }
}

/// The walk behind [`Symbol::runs`]: where the next run is looked for.
struct Runs<'a> {
    symbol: &'a Symbol,
    row: usize,
    col: usize,
}

impl Iterator for Runs<'_> {
    type Item = (usize, usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        let size = self.symbol.size;
        while self.row < size {
            let row = &self.symbol.dark[self.row * size..(self.row + 1) * size];
            while self.col < size && !row[self.col] {
                self.col += 1;
            }
            if self.col < size {
                let start = self.col;
                while self.col < size && row[self.col] {
                    self.col += 1;
                }
                return Some((self.row, start, self.col - start));
            }
            self.row += 1;
            self.col = 0;
        }
        None
    }
}

/// The characters alphanumeric mode holds.
const ALPHANUMERIC: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

/// The eight mask patterns, in the order of their numbers.
const MASKS: [MaskPattern; 8] = [
    MaskPattern::Checkerboard,
    MaskPattern::HorizontalLines,
    MaskPattern::VerticalLines,
    MaskPattern::DiagonalLines,
    MaskPattern::LargeCheckerboard,
    MaskPattern::Fields,
    MaskPattern::Diamonds,
    MaskPattern::Meadow,
];

/// Lay `bits` out as a symbol under the mask with the lowest penalty,
/// scored the way the web half's encoder scores it and, on a tie, the lowest
/// numbered: the two halves pick the same mask, so one value is one symbol.
fn symbol(bits: Bits, ec: EcLevel) -> Result<Symbol, String> {
    let version = bits.version();
    let size = version.width() as usize;
    let data = bits.into_bytes();
    let (data, ecc) =
        qrcode::ec::construct_codewords(&data, version, ec).map_err(|e| e.to_string())?;
    let mut canvas = Canvas::new(version, ec);
    canvas.draw_all_functional_patterns();
    canvas.draw_data(&data, &ecc);
    let mut best: Option<(u32, Vec<bool>)> = None;
    for mask in MASKS {
        let mut masked = canvas.clone();
        masked.apply_mask(mask);
        let dark: Vec<bool> = masked
            .into_colors()
            .into_iter()
            .map(|c| c == Color::Dark)
            .collect();
        let score = penalty(&dark, size);
        if best.as_ref().is_none_or(|(least, _)| score < *least) {
            best = Some((score, dark));
        }
    }
    let (_, dark) = best.expect("eight masks were tried");
    Ok(Symbol { size, dark })
}

/// The penalty the QR specification scores a masked symbol by: runs of five
/// or more, 2x2 blocks, finder-like patterns, and the dark-light balance.
/// A port of the scoring in the web half's encoder (Project Nayuki's QR Code
/// generator, MIT), so both halves score every mask alike.
fn penalty(dark: &[bool], size: usize) -> u32 {
    const N1: u32 = 3;
    const N2: u32 = 3;
    const N3: u32 = 40;
    const N4: u32 = 10;
    let at = |x: usize, y: usize| dark[y * size + x];
    let add_history = |run: usize, history: &mut [usize; 7]| {
        let run = if history[0] == 0 { run + size } else { run };
        history.copy_within(0..6, 1);
        history[0] = run;
    };
    let count_patterns = |history: &[usize; 7]| -> u32 {
        let n = history[1];
        let core =
            n > 0 && history[2] == n && history[3] == n * 3 && history[4] == n && history[5] == n;
        u32::from(core && history[0] >= n * 4 && history[6] >= n)
            + u32::from(core && history[6] >= n * 4 && history[0] >= n)
    };
    let mut result = 0;
    // Rows, then columns: runs of one colour and finder-like patterns.
    for line in 0..2 {
        for i in 0..size {
            let module = |j: usize| if line == 0 { at(j, i) } else { at(i, j) };
            let mut run_color = false;
            let mut run = 0;
            let mut history = [0usize; 7];
            for j in 0..size {
                if module(j) == run_color {
                    run += 1;
                    if run == 5 {
                        result += N1;
                    } else if run > 5 {
                        result += 1;
                    }
                } else {
                    add_history(run, &mut history);
                    if !run_color {
                        result += count_patterns(&history) * N3;
                    }
                    run_color = module(j);
                    run = 1;
                }
            }
            if run_color {
                add_history(run, &mut history);
                run = 0;
            }
            add_history(run + size, &mut history);
            result += count_patterns(&history) * N3;
        }
    }
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = at(x, y);
            if c == at(x + 1, y) && c == at(x, y + 1) && c == at(x + 1, y + 1) {
                result += N2;
            }
        }
    }
    let dark_count = dark.iter().filter(|d| **d).count();
    let total = size * size;
    // The smallest k with (45 - 5k)% <= dark <= (55 + 5k)%.
    let k = (dark_count * 20).abs_diff(total * 10).div_ceil(total) - 1;
    result + k as u32 * N4
}

/// The QR symbol for `text` at `level`.
///
/// # Errors
///
/// The text does not fit the largest symbol at that level.
pub fn encode(text: &str, level: Level) -> Result<Symbol, String> {
    let data = text.as_bytes();
    let ec = level.ec();
    for version in 1..=40 {
        let mut bits = Bits::new(Version::Normal(version));
        let pushed = if !data.is_empty() && data.iter().all(u8::is_ascii_digit) {
            bits.push_numeric_data(data)
        } else if !data.is_empty() && data.iter().all(|b| ALPHANUMERIC.contains(b)) {
            bits.push_alphanumeric_data(data)
        } else {
            bits.push_byte_data(data)
        };
        match pushed.and_then(|()| bits.push_terminator(ec)) {
            Ok(()) => {}
            Err(QrError::DataTooLong) => continue,
            Err(e) => return Err(e.to_string()),
        }
        return symbol(bits, ec);
    }
    Err(format!(
        "the value is {} bytes, more than a QR code holds at error correction level {}",
        data.len(),
        match level {
            Level::Low => "L",
            Level::Medium => "M",
            Level::Quartile => "Q",
            Level::High => "H",
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_version_that_holds_the_text_is_used() {
        // Version 1 at M holds 14 bytes, 20 alphanumeric characters and 34
        // digits.
        assert_eq!(encode("hello", Level::Medium).unwrap().size, 21);
        assert_eq!(encode(&"7".repeat(34), Level::Medium).unwrap().size, 21);
        assert_eq!(encode(&"7".repeat(35), Level::Medium).unwrap().size, 25);
        assert_eq!(
            encode("HELLO WORLD 12345678", Level::Medium).unwrap().size,
            21
        );
        assert_eq!(
            encode("hello world 12345678", Level::Medium).unwrap().size,
            25
        );
    }

    #[test]
    fn a_higher_level_takes_a_larger_symbol() {
        let text = "https://lumenfx.dev/docs";
        let low = encode(text, Level::Low).unwrap().size;
        let high = encode(text, Level::High).unwrap().size;
        assert!(high > low, "{low} {high}");
    }

    #[test]
    fn text_past_the_largest_symbol_is_refused() {
        let error = encode(&"x".repeat(3000), Level::High).unwrap_err();
        assert!(error.contains("3000 bytes"), "{error}");
        assert!(error.ends_with("level H"), "{error}");
    }

    /// The rows `symbol` draws, dark as `1`.
    fn rows(symbol: &Symbol) -> Vec<String> {
        (0..symbol.size)
            .map(|y| {
                (0..symbol.size)
                    .map(|x| if symbol.is_dark(x, y) { '1' } else { '0' })
                    .collect()
            })
            .collect()
    }

    /// The symbols the web half's encoder draws for the same text, captured
    /// from web/qrcodegen.js: the two halves pick the same mode, version and
    /// mask, so one value is one symbol on every target.
    #[test]
    fn the_symbol_is_the_one_the_web_half_draws() {
        let hello = "111111100110001111111/100000101100001000001/101110100101101011101/\
                     101110100011001011101/101110101100101011101/100000100000101000001/\
                     111111101010101111111/000000000011100000000/101010100101000010010/\
                     001011000010001000011/010100101110100011111/110010000000001000010/\
                     011010110010101010000/000000001111010100111/111111100011011100111/\
                     100000100011110110000/101110101011011100011/101110100100001100110/\
                     101110101110100010101/100000100100001010010/111111101110101100011";
        assert_eq!(
            rows(&encode("hello", Level::Medium).unwrap()).join("/"),
            hello
        );
        let lumen = "1111111000011101001111111/1000001001011010001000001/\
                     1011101001100100101011101/1011101001101110001011101/\
                     1011101010100010101011101/1000001001010111001000001/\
                     1111111010101010101111111/0000000011000001000000000/\
                     0011001111110001111010000/1010010101010100101100101/\
                     0111111110100010000110000/1010110111010100110011110/\
                     1110011010010110011001011/0010110010000110110111110/\
                     0101101011010101111000110/1010000000011100100100001/\
                     0011001101011011111110011/0000000010010011100011000/\
                     1111111011111111101010111/1000001000001000100011001/\
                     1011101000101110111111101/1011101011000000001100101/\
                     1011101011100010010111110/1000001001010010111101100/\
                     1111111001001010100111011";
        assert_eq!(
            rows(&encode("HELLO_LUMEN", Level::High).unwrap()).join("/"),
            lumen
        );
    }

    #[test]
    fn the_level_reads_any_case_and_falls_back_to_medium() {
        assert_eq!(Level::parse("l"), Level::Low);
        assert_eq!(Level::parse(" Q "), Level::Quartile);
        assert_eq!(Level::parse("H"), Level::High);
        assert_eq!(Level::parse("M"), Level::Medium);
        assert_eq!(Level::parse("best"), Level::Medium);
    }

    #[test]
    fn runs_cover_exactly_the_dark_modules() {
        let symbol = encode("runs", Level::Medium).unwrap();
        let mut painted = vec![false; symbol.size * symbol.size];
        for (y, x, len) in symbol.runs() {
            assert!(len > 0);
            for dx in 0..len {
                assert!(!painted[y * symbol.size + x + dx], "runs overlap");
                painted[y * symbol.size + x + dx] = true;
            }
        }
        assert_eq!(painted, symbol.dark);
        // The finder pattern's top row is a run of seven.
        assert!(symbol.runs().any(|run| run == (0, 0, 7)));
        assert!(symbol.is_dark(0, 0));
        assert!(!symbol.is_dark(symbol.size, 0));
    }
}
