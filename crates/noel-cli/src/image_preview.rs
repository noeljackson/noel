//! Images in the transcript, as terminal cells.
//!
//! A terminal is a grid of cells; an image is pixels. The one rendering every
//! terminal can show is a mosaic of half-blocks: each cell holds `▀` or `▀`'s
//! lower twin, with a foreground for the upper pixel and a background for the
//! lower, so a cell is two pixels tall and one column wide. Ratatui diffs it
//! like any text, it scrolls with the transcript, and it survives a resize,
//! tmux and the alternate screen.
//!
//! Pixel protocols (Kitty graphics, iTerm2 inline images, Sixel) draw real
//! pictures but write escape sequences outside the cell grid, which a cell
//! diff does not know about; they are an overlay, not this. This is the
//! rendering every terminal has.

use image::imageops::FilterType;
use image::DynamicImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::tui::ImageMode;

/// A decoded image shared by the rows that show it. Equal to itself and to
/// its clones, and to nothing else: a transcript's rows are compared to
/// learn whether it changed, and an image is the same image or another one,
/// never "equal pixels". Compares by the shared image, not pixel by pixel.
#[derive(Clone, Debug)]
pub(crate) struct SharedImage {
    pub(crate) image: std::sync::Arc<DynamicImage>,
    /// The image's id in the graphics protocol, which its placeholder cells
    /// carry as their colour. Ids count up from 1 and never repeat in a
    /// session, so a scrolled-back image is never taken for a newer one.
    pub(crate) id: u32,
    /// The bytes to transmit, once, before the frame that first shows it.
    pub(crate) png: Vec<u8>,
}

impl PartialEq for SharedImage {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.image, &other.image)
    }
}

impl Eq for SharedImage {}

/// The next protocol image id. Ids are per process, which is the protocol's
/// namespace: a terminal forgets an image when the process that sent it goes.
fn next_image_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl SharedImage {
    /// Decodes `bytes` and prepares it: the image to draw, a fresh id, and
    /// its bytes as PNG for the protocol (a PNG is sent as it is; any other
    /// format is re-encoded, so one transmit path serves every decoder).
    pub(crate) fn new(bytes: &[u8]) -> Result<Self, String> {
        let image = decode(bytes)?;
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            image: std::sync::Arc::new(image),
            id: next_image_id(),
            png,
        })
    }
}

// ─── real pixels: the Kitty graphics protocol ───────────────────────────────
//
// Kitty, Ghostty, WezTerm and others draw real images, not cells. The
// protocol is an APC sequence, `<ESC>_G<control>;<payload><ESC>\`, with the
// payload base64 and at most 4096 bytes per chunk (`m=1` on every chunk but
// the last). A PNG goes over as it is (`f=100`): the terminal decodes it.
//
// The image is not placed at screen cells, which would leave it behind when
// the transcript scrolls. It is a *virtual placement* (`U=1`), displayed by
// a placeholder character that is ordinary text: U+10EEEE with two
// diacritics for its row and column in the image, its foreground colour the
// image id. Ratatui diffs, scrolls and inserts those cells like any text,
// and the terminal moves the picture with them. (Kitty >= 0.28, Ghostty.)
//
// Source: kitty's `docs/graphics-protocol.rst` and `parse-graphics-command.h`.

/// The base64 length of one chunk: the protocol limits an escape sequence,
/// and kitty's own `icat` uses 4096.
const CHUNK: usize = 4096;

/// The protocol's diacritics for the numbers 0 to 255 (a placeholder's row
/// and column, and an image id's most significant byte), in its order:
/// kitty's `gen/rowcolumn-diacritics.txt`, a chosen list and not a range.
const DIACRITICS: [char; 256] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}',
    '\u{082D}', '\u{0951}', '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}',
    '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}',
    '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}',
    '\u{1DC5}', '\u{1DC6}', '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}',
    '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}', '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}',
    '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}', '\u{1DE0}', '\u{1DE1}',
    '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}',
    '\u{20E9}', '\u{20F0}', '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}',
    '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}', '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}',
    '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}', '\u{2DF1}', '\u{2DF2}',
    '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}',
    '\u{A6F0}', '\u{A6F1}', '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}',
];

/// Transmit `png` and place it virtually, in `columns` by `rows` cells,
/// as image `id`, without a reply (`q=2`, so nothing the host reads back).
/// One APC sequence per chunk of at most 4096 base64 bytes: `m=1` on every
/// chunk but the last, which carries the keys and `m=0`.
pub(crate) fn kitty_transmit(png: &[u8], id: u32, columns: u16, rows: u16) -> Vec<u8> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(png);
    let mut out = Vec::new();
    let chunks: Vec<&str> = encoded
        .as_bytes()
        .chunks(CHUNK)
        .map(|chunk| std::str::from_utf8(chunk).expect("base64 is ASCII"))
        .collect();
    let last = chunks.len().saturating_sub(1);
    for (index, chunk) in chunks.iter().enumerate() {
        let control = if index == 0 {
            format!(
                "a=T,f=100,q=2,i={id},U=1,c={columns},r={rows},m={}",
                u8::from(index != last)
            )
        } else {
            format!("m={}", u8::from(index != last))
        };
        out.extend_from_slice(b"\x1b_G");
        out.extend_from_slice(control.as_bytes());
        out.push(b';');
        out.extend_from_slice(chunk.as_bytes());
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// The colour a placeholder for image `id` carries: the id's low bytes,
/// least significant in red.
pub(crate) fn id_colour(id: u32) -> Color {
    let [_, r, g, b] = id.to_be_bytes();
    Color::Rgb(r, g, b)
}

/// A placeholder cell: U+10EEEE, the diacritics of its row and then its
/// column, and the image `id` as the foreground colour, its low byte in the
/// red channel (the spec's id 42 prints as `38;5;42`). An id above 24 bits
/// carries its most significant byte as a third diacritic. The terminal
/// fits the image to the rectangle of its placeholders, aspect preserved.
pub(crate) fn kitty_placeholder(id: u32, row: u8, column: u8) -> (String, Color) {
    // Row first, then column: in the spec's 2x2 the first diacritic is
    // what changes down the terminal's rows, the second across its columns.
    let mut text = String::from('\u{10EEEE}');
    text.push(DIACRITICS[usize::from(row)]);
    text.push(DIACRITICS[usize::from(column)]);
    let [msb, _, _, _] = id.to_be_bytes();
    if msb != 0 {
        text.push(DIACRITICS[usize::from(msb)]);
    }
    (text, id_colour(id))
}

/// The placeholder rows of an image `id` shown in `columns` by `rows` cells.
pub(crate) fn kitty_placeholder_rows(
    id: u32,
    columns: u16,
    rows: u16,
) -> Vec<Vec<(String, Color)>> {
    (0..rows.min(u8::MAX as u16))
        .map(|row| {
            (0..columns.min(u8::MAX as u16))
                .map(|column| kitty_placeholder(id, row as u8, column as u8))
                .collect()
        })
        .collect()
}

/// The cells a decoded image is shown over, by the same fit its rows use,
/// so the placement the terminal fits to and the placeholders that show it
/// agree.
pub(crate) fn fit_cells(image: &DynamicImage) -> (u16, u16) {
    match fit(
        image.width(),
        image.height(),
        Rect::new(0, 0, MAX_CELLS_WIDE, MAX_CELLS_TALL),
    ) {
        ImagePreview::Mosaic {
            cell_width,
            cell_height,
        } => (cell_width, cell_height),
        _ => (1, 1),
    }
}

pub(crate) fn fit_columns(image: &DynamicImage) -> u16 {
    fit_cells(image).0
}

pub(crate) fn fit_rows(image: &DynamicImage) -> u16 {
    fit_cells(image).1
}

/// The rows an image takes in the transcript, as text: one [`Line`] per
/// cell row, which is what the layout, the selection and the scrollback
/// already carry. In [`ImageMode::Pixels`] each cell is a protocol
/// placeholder whose foreground colour is the image id; in
/// [`ImageMode::Mosaic`] a half-block with the two pixels it stands for.
///
/// The rows are `synthetic`: they are not a slice of any source text, and
/// the text a copy or a search sees for the entry is the caller's to give
/// (a plain marker), never these.
pub(crate) fn image_rows(
    image: &DynamicImage,
    id: u32,
    mode: ImageMode,
    width: u16,
) -> Vec<Line<'static>> {
    let area = Rect::new(0, 0, width, u16::MAX);
    let ImagePreview::Mosaic {
        cell_width,
        cell_height,
    } = fit(image.width(), image.height(), area)
    else {
        return Vec::new();
    };
    // Centered in the row: as far from the left edge as from the right,
    // one more space on the right when the difference is odd, and the row
    // filled to its width so nothing shows to the right of the image. The
    // margins are ordinary spaces, outside the grid, so a placeholder's
    // row and column still count from the image's first cell.
    let free = width.saturating_sub(cell_width);
    let (left, right) = (free / 2, free - free / 2);
    let margin = |line: Line<'static>| {
        if free == 0 {
            return line;
        }
        let mut spans = Vec::with_capacity(line.spans.len() + 2);
        if left > 0 {
            spans.push(Span::raw(" ".repeat(usize::from(left))));
        }
        spans.extend(line.spans);
        if right > 0 {
            spans.push(Span::raw(" ".repeat(usize::from(right))));
        }
        Line::from(spans)
    };
    match mode {
        ImageMode::Pixels => kitty_placeholder_rows(id, cell_width, cell_height)
            .into_iter()
            .map(|row| {
                margin(Line::from(
                    row.into_iter()
                        .map(|(text, color)| Span::styled(text, Style::default().fg(color)))
                        .collect::<Vec<_>>(),
                ))
            })
            .collect(),
        ImageMode::Mosaic => {
            // The mosaic draws into a buffer; copy its cells out as lines.
            let mut buffer = Buffer::empty(Rect::new(0, 0, cell_width, cell_height));
            draw_mosaic(image, area, &mut buffer);
            let cells: Vec<(String, Color, Color)> = (0..cell_height)
                .flat_map(|y| (0..cell_width).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let cell = &buffer[(x, y)];
                    (cell.symbol().to_owned(), cell.fg, cell.bg)
                })
                .collect();
            cells
                .chunks(cell_width as usize)
                .map(|row| {
                    margin(Line::from(
                        row.iter()
                            .map(|(symbol, fg, bg)| {
                                Span::styled(symbol.clone(), Style::default().fg(*fg).bg(*bg))
                            })
                            .collect::<Vec<_>>(),
                    ))
                })
                .collect()
        }
        ImageMode::Off => Vec::new(),
    }
}

/// The largest image shown in cells, in either dimension. A `read` of a
/// photo should not take the whole screen; the model sees the file, the
/// user sees what it is.
pub(crate) const MAX_CELLS_WIDE: u16 = 40;
pub(crate) const MAX_CELLS_TALL: u16 = 12;

/// How an image is shown: the cells it takes, and why it does not when it
/// does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImagePreview {
    Mosaic {
        /// Pixels per cell row: two, one for each half of the block.
        cell_width: u16,
        cell_height: u16,
    },
    /// Decoded, but smaller than one whole cell.
    TooSmall,
}

/// The cells a decoded image takes, keeping its aspect ratio, within
/// `available` and the bounds above. Every mosaic pixel is half a cell
/// tall, so an image of `h` pixels shown at `2h` cell rows would be square.
pub(crate) fn fit(width: u32, height: u32, available: Rect) -> ImagePreview {
    if width == 0 || height == 0 {
        return ImagePreview::TooSmall;
    }
    let max_w = available.width.clamp(1, MAX_CELLS_WIDE);
    let max_h = available.height.clamp(1, MAX_CELLS_TALL);
    // The cell aspect: a terminal cell is about twice as tall as it is wide,
    // so two half-block pixels stack to roughly a square pixel of the image.
    // Scale to fit both bounds; the smaller ratio wins. Never above 1: an
    // image has no more detail than its pixels, so a small one is shown at
    // its size, not blown up to fill the area.
    let ratio_w = max_w as f64 / width as f64;
    let ratio_h = (max_h as f64 * 2.0) / height as f64;
    let ratio = ratio_w.min(ratio_h).min(1.0);
    let cell_width = ((width as f64 * ratio).round() as u16).clamp(1, max_w);
    // Each cell row is two image rows.
    let cell_height = ((height as f64 * ratio / 2.0).round() as u16).clamp(1, max_h);
    if cell_width == 0 || cell_height == 0 {
        return ImagePreview::TooSmall;
    }
    ImagePreview::Mosaic {
        cell_width,
        cell_height,
    }
}

/// Decodes `bytes` as an image the build can decode.
pub(crate) fn decode(bytes: &[u8]) -> Result<DynamicImage, String> {
    image::load_from_memory(bytes).map_err(|error| error.to_string())
}

/// Draws `image` into `area` as half-blocks, scaled to the cells `fit`
/// gave it (top-left of `area`); the rest of `area` is left as it is.
pub(crate) fn draw_mosaic(image: &DynamicImage, area: Rect, buffer: &mut Buffer) {
    let ImagePreview::Mosaic {
        cell_width,
        cell_height,
    } = fit(image.width(), image.height(), area)
    else {
        return;
    };
    let w = cell_width.min(area.width);
    let h = cell_height.min(area.height);
    // One pixel per half-cell: `w` columns, `2h` rows.
    // Nearest, not a smoothing filter: a pixel-art image or a screenshot
    // stays crisp, and a photo at this size loses nothing a filter would
    // keep (the cells are too coarse to show it).
    let resized = image.resize_exact(w as u32, (h as u32) * 2, FilterType::Nearest);
    let rgba = resized.to_rgba8();
    for row in 0..h {
        for col in 0..w {
            let top = rgba.get_pixel(col as u32, row as u32 * 2);
            let bottom = rgba.get_pixel(col as u32, row as u32 * 2 + 1);
            let x = area.x + col;
            let y = area.y + row;
            if x >= buffer.area.width || y >= buffer.area.height {
                continue;
            }
            // The index returns a copy; the cell is styled and written back.
            let mut cell = buffer[(x, y)].clone();
            cell.set_char('▀');
            cell.set_fg(rgba_to_color(top));
            cell.set_bg(rgba_to_color(bottom));
            buffer[(x, y)] = cell;
        }
    }
}

/// A pixel as a terminal colour: truecolour, which the ratatui backend
/// writes as 24-bit escapes and every terminal in use accepts. An alpha of
/// zero shows the terminal's default background rather than black.
fn rgba_to_color(pixel: &image::Rgba<u8>) -> Color {
    let [r, g, b, a] = pixel.0;
    if a == 0 {
        return Color::Reset;
    }
    // Composite a partial alpha over the default background (taken as
    // black here, as the transcript's is): the colour shown is what the
    // pixel would look like over it.
    let over = |c: u8| ((c as u16 * a as u16) / 255) as u8;
    Color::Rgb(over(r), over(g), over(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImage as _;
    use ratatui::buffer::Buffer;

    fn area(w: u16, h: u16) -> Rect {
        Rect::new(0, 0, w, h)
    }

    #[test]
    fn fit_keeps_the_aspect_ratio_within_the_bounds() {
        // Invariants, for any image and area: at least one cell, within
        // both bounds, and the aspect ratio kept to within a cell (a
        // terminal cell is two half-block pixels tall).
        for (w, h) in [(1000u32, 500u32), (500, 1000), (1, 1), (3, 9), (9999, 7)] {
            for (aw, ah) in [(80u16, 24u16), (10, 4), (1, 1), (120, 50)] {
                let ImagePreview::Mosaic {
                    cell_width,
                    cell_height,
                } = fit(w, h, area(aw, ah))
                else {
                    panic!("{w}x{h} into {aw}x{ah} is an image");
                };
                assert!(cell_width >= 1 && cell_height >= 1, "{w}x{h} {aw}x{ah}");
                assert!(
                    cell_width <= aw.min(MAX_CELLS_WIDE),
                    "{w}x{h} {aw}x{ah}: {cell_width}"
                );
                assert!(
                    cell_height <= ah.min(MAX_CELLS_TALL),
                    "{w}x{h} {aw}x{ah}: {cell_height}"
                );
                // The aspect ratio is kept to within a cell, unless the
                // area is too small for the image to have one there (a
                // 2:1 image in a single cell is a single cell).
                if aw > 1 && ah > 1 && cell_width > 1 && cell_height > 1 {
                    let shown_ratio = cell_width as f64 / (cell_height as f64 * 2.0);
                    let ratio = w as f64 / h as f64;
                    assert!(
                        (shown_ratio / ratio - 1.0).abs() < 0.6,
                        "{w}x{h} {aw}x{ah}: shown {shown_ratio:.3} vs {ratio:.3}"
                    );
                }
                // Never above the image's own size.
                assert!(
                    cell_width as u32 * 2 <= (w * 2).max(2) || cell_width as u32 <= w,
                    "no upscaling: {cell_width} cols for {w}px"
                );
            }
        }
        // Two exactly computable cases: the column bound for a wide image
        // (40 columns of a 2:1 image are 20 pixels, 10 rows), and the row
        // bound for a tall one (4 rows are 8 pixels, a quarter of 500 wide).
        assert_eq!(
            fit(1000, 500, area(80, 24)),
            ImagePreview::Mosaic {
                cell_width: 40,
                cell_height: 10
            }
        );
        assert_eq!(
            fit(500, 2000, area(80, 4)),
            ImagePreview::Mosaic {
                cell_width: 2,
                cell_height: 4
            }
        );
    }

    #[test]
    fn decode_reads_a_png_and_says_what_it_cannot() {
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let image = decode(png).expect("a 1x1 png decodes");
        assert_eq!((image.width(), image.height()), (1, 1));
        assert!(decode(b"not an image").is_err());
    }

    #[test]
    fn mosaic_draws_two_pixels_per_cell_and_leaves_the_rest() {
        // An image already the cells' size (2 pixels per column, 2 per
        // row): one cell per two stacked pixels, exactly, and no scaling.
        let mut image = DynamicImage::new_rgba8(2, 2);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, image::Rgba([0, 255, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([0, 0, 255, 255]));
        image.put_pixel(1, 1, image::Rgba([255, 255, 0, 255]));
        // The area is exactly its fit: 2 columns, 1 row.
        let mut buffer = Buffer::empty(area(2, 1));
        draw_mosaic(&image, area(2, 1), &mut buffer);
        let cell = buffer[(0, 0)].clone();
        assert_eq!(cell.symbol(), "\u{2580}");
        assert_eq!(
            cell.fg,
            Color::Rgb(255, 0, 0),
            "the upper pixel is the foreground"
        );
        assert_eq!(
            cell.bg,
            Color::Rgb(0, 0, 255),
            "the lower pixel is the background"
        );
        let cell = buffer[(1, 0)].clone();
        assert_eq!(cell.fg, Color::Rgb(0, 255, 0));
        assert_eq!(cell.bg, Color::Rgb(255, 255, 0));
    }

    #[test]
    fn mosaic_leaves_the_cells_beyond_its_fit_alone() {
        let image = DynamicImage::new_rgba8(1, 1);
        let mut buffer = Buffer::empty(area(4, 2));
        buffer[(3, 1)].set_char('x');
        draw_mosaic(&image, area(4, 2), &mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "\u{2580}", "the image is drawn");
        // A 1x1 image fits one column and one row; nothing else is touched
        // (the bounds cap a 1-pixel image, it is not scaled up to fill).
        assert_eq!(buffer[(3, 1)].symbol(), "x");
    }

    #[test]
    fn a_transparent_pixel_shows_the_default_background() {
        let mut image = DynamicImage::new_rgba8(1, 2);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([0, 0, 0, 0]));
        let mut buffer = Buffer::empty(area(1, 1));
        draw_mosaic(&image, area(1, 1), &mut buffer);
        let cell = buffer[(0, 0)].clone();
        assert_eq!(cell.fg, Color::Rgb(255, 0, 0));
        assert_eq!(cell.bg, Color::Reset);
    }

    // ─── the Kitty protocol, against the spec's own examples ───────────────

    /// The spec's 2x2 placeholder for image 42, printed with `38;5;42`:
    /// U+10EEEE, the column diacritic, the row diacritic (spec: "U+305 is
    /// 0 and U+30D is 1").
    /// An image is centered in the width it is given: as much space on
    /// its left as on its right (one more on the right when the difference
    /// is odd), in both renderings, and the margin is spaces, so the grid
    /// of placeholders still starts at its own first cell.
    #[test]
    fn image_rows_are_centered() {
        // A 1x2 image (two pixels tall, one wide): one cell, one row.
        let mut image = DynamicImage::new_rgba8(1, 2);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([0, 0, 255, 255]));
        for mode in [ImageMode::Pixels, ImageMode::Mosaic] {
            for width in [1u16, 2, 3, 4, 11, 80] {
                let rows = image_rows(&image, 7, mode, width);
                assert_eq!(rows.len(), 1, "{mode:?} w={width}: one cell tall");
                let line = &rows[0];
                assert_eq!(
                    line.width() as u16,
                    width,
                    "{mode:?} w={width}: the row fills the width"
                );
                let all: String = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                let leading = all.chars().take_while(|c| *c == ' ').count();
                let trailing = all.chars().rev().take_while(|c| *c == ' ').count();
                assert_eq!(
                    leading,
                    usize::from((width - 1) / 2),
                    "{mode:?} w={width}: the left margin"
                );
                assert_eq!(
                    leading + 1 + trailing,
                    usize::from(width),
                    "{mode:?} w={width}: image and margins fill the row (spans: {:?}, width {})",
                    line.spans
                        .iter()
                        .map(|s| s.content.clone())
                        .collect::<Vec<_>>(),
                    line.width()
                );
                let cell = line
                    .spans
                    .iter()
                    .find(|span| !span.content.chars().all(|c| c == ' '))
                    .expect("the image's cell");
                if let ImageMode::Pixels = mode {
                    // The grid still starts at the image's own (0, 0).
                    assert!(
                        cell.content.starts_with(&kitty_placeholder(7, 0, 0).0),
                        "{mode:?} w={width}: {:?}",
                        cell.content
                    );
                } else {
                    assert_eq!(cell.content, "\u{2580}", "{mode:?} w={width}");
                }
            }
        }
        // Wider than one cell: the whole image sits between its margins.
        let image = DynamicImage::new_rgba8(40, 20);
        let rows = image_rows(&image, 9, ImageMode::Pixels, 80);
        let line = &rows[0];
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        let image_at = text.find('\u{10EEEE}').expect("the image");
        let last_image = text.rfind('\u{0305}').expect("its last diacritic");
        assert_eq!(image_at, (80 - 40) / 2, "the left margin");
        assert!(
            last_image >= image_at + 40 * 2,
            "40 columns of placeholders, unbroken by the margin"
        );
    }

    #[test]
    fn placeholder_cells_match_the_spec_example() {
        // The spec prints this 2x2 for image 42 (its diacritics: U+305 = 0,
        // U+30D = 1), and labels the cells (row, column):
        //   line 1:  U+305 U+305   U+305 U+30D     -> (0,0) (0,1)
        //   line 2:  U+30D U+305   U+30D U+30D     -> (1,0) (1,1)
        // The first diacritic is the row (it changes down the lines), the
        // second the column (it changes across).
        let (c00, fg) = kitty_placeholder(42, 0, 0);
        assert_eq!(c00, "\u{10EEEE}\u{0305}\u{0305}");
        assert_eq!(fg, Color::Rgb(0, 0, 42), "the id is the foreground colour");
        assert_eq!(
            kitty_placeholder(42, 0, 1).0,
            "\u{10EEEE}\u{0305}\u{030D}",
            "(row 0, column 1)"
        );
        assert_eq!(
            kitty_placeholder(42, 1, 0).0,
            "\u{10EEEE}\u{030D}\u{0305}",
            "(row 1, column 0)"
        );
        assert_eq!(
            kitty_placeholder(42, 1, 1).0,
            "\u{10EEEE}\u{030D}\u{030D}",
            "(row 1, column 1)"
        );
        // A 2x2 grid is two lines of two cells, in that order.
        let rows = kitty_placeholder_rows(42, 2, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(
            rows[0][1].0, "\u{10EEEE}\u{0305}\u{030D}",
            "line 0, column 1"
        );
        assert_eq!(
            rows[1][0].0, "\u{10EEEE}\u{030D}\u{0305}",
            "line 1, column 0"
        );
        assert_eq!(rows[1][1].0, "\u{10EEEE}\u{030D}\u{030D}");
        // The spec's second example: id 33554474 = 42 + (2 << 24) adds the
        // diacritic of 2 (U+30E) as a third character, the colour still 42.
        let (cell, fg) = kitty_placeholder(42 + (2 << 24), 0, 0);
        assert_eq!(cell, "\u{10EEEE}\u{0305}\u{0305}\u{030E}");
        assert_eq!(fg, Color::Rgb(0, 0, 42));
    }

    /// The diacritics are kitty's chosen list, not a range: the 7th entry
    /// is U+0312 and the 256th U+A8E5.
    #[test]
    fn diacritics_are_the_protocols_table() {
        assert_eq!(DIACRITICS[0], '\u{0305}');
        assert_eq!(DIACRITICS[1], '\u{030D}');
        assert_eq!(DIACRITICS[4], '\u{0312}');
        assert_eq!(DIACRITICS[6], '\u{033E}');
        assert_eq!(DIACRITICS[255], '\u{A8E5}');
        assert_eq!(
            DIACRITICS
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            256
        );
    }

    /// A small PNG is one sequence: transmit (`a=T`), PNG (`f=100`), quiet
    /// (`q=2`), the id, a virtual placement (`U=1`) of `c` by `r` cells, and
    /// `m=0` as the last chunk, with the base64 between `;` and the ST.
    #[test]
    fn transmit_is_one_apc_sequence_for_a_small_png() {
        let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47];
        let bytes = kitty_transmit(png, 7, 20, 6);
        let text = String::from_utf8(bytes.clone()).expect("ASCII");
        let head = "\x1b_Ga=T,f=100,q=2,i=7,U=1,c=20,r=6,m=0;";
        assert!(text.starts_with(head), "{text:?}");
        let rest = &text[head.len()..];
        let payload = rest
            .strip_suffix("\x1b\\")
            .expect("the sequence ends with ST");
        use base64::Engine as _;
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .expect("base64"),
            png
        );
        // Exactly one sequence.
        assert_eq!(text.matches("\x1b_G").count(), 1);
    }

    /// A larger PNG is chunked: at most 4096 base64 bytes per sequence,
    /// `m=1` on every chunk but the last, the keys on the first only.
    #[test]
    fn transmit_chunks_large_pngs() {
        // 3 chunks of base64 worth of bytes: 2 * 4096 * 3 / 4 + 1.
        let png = vec![0xAB; 2 * CHUNK * 3 / 4 + 5];
        let bytes = kitty_transmit(&png, 1, 40, 12);
        let text = String::from_utf8(bytes).expect("ASCII");
        let sequences: Vec<&str> = text.split("\x1b_G").skip(1).collect();
        assert_eq!(sequences.len(), 3, "{sequences:?}");
        for (index, sequence) in sequences.iter().enumerate() {
            let (control, rest) = sequence.split_once(';').expect("control;payload");
            let payload = rest.strip_suffix("\x1b\\").expect("ST");
            assert!(
                payload.len() <= CHUNK,
                "chunk {index} is {} bytes",
                payload.len()
            );
            let m = if index == sequences.len() - 1 {
                "0"
            } else {
                "1"
            };
            if index == 0 {
                assert!(control.ends_with(&format!(",m={m}")), "{control}");
                assert!(control.contains("f=100") && control.contains("i=1"));
            } else {
                assert_eq!(control, format!("m={m}"), "continuations carry only m");
            }
        }
    }

    /// The query the startup batch sends (`color_query`) is the spec's
    /// query with a payload, id 31, the form Ghostty answers. (The `e=`
    /// feature query is not used: Ghostty 1.4 rejects it.)
    #[test]
    fn the_batch_queries_images() {
        let batch = crate::color_query::TERMINAL_COLOR_QUERY;
        assert!(
            batch.contains("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"),
            "{batch:?}"
        );
        assert!(!batch.contains("e=T"), "the feature query is not sent");
        assert!(batch.ends_with("\x1b[c"), "DA1 ends the batch");
    }
}
