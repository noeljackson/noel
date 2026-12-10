//! The TUI's terminal color query: write upstream's query batch, collect
//! the replies without blocking for a bounded time, and hand the reported
//! colors to the system theme. Upstream's TUI does this inside its input
//! pump; here it runs before the event loop takes the terminal, so it is
//! the only reader of stdin while it lasts.
//!
//! It never changes what a read on stdin does: `O_NONBLOCK` belongs to
//! the open file description that a `dup` shares with stdin, and setting
//! it there made crossterm's own read of stdin fail with EAGAIN
//! (`Resource temporarily unavailable`, os error 11) whenever the two
//! raced for a reply. Each reply arrives whole and ends at a terminator,
//! so the query reads a byte only when one is waiting, and only while the
//! bytes read are a reply's. A plain key typed during the query is kept
//! for the event loop; a key's escape sequence is not told from the start
//! of a reply before its second byte, so the query ends on it and the
//! event loop gets an escape key. Both can only happen in the query's
//! first frames, before the first is drawn.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use noel_tui::{OscColorTarget, Rgb, TerminalColors, TerminalReply};

/// Default colors, palette colors 0-15, and a trailing primary device
/// attributes (DA1) request: every terminal answers DA1 and terminals
/// answer in order, so the DA1 reply marks the end of the color replies,
/// including for terminals that ignore the color queries.
pub(crate) const TERMINAL_COLOR_QUERY: &str = concat!(
    // First, because the batch ends as soon as every colour has answered
    // (no DA1 needed): anything asked after the colours would not be read.
    // Does the terminal draw the Kitty graphics protocol (real images that
    // scroll as text)? The spec's query with a payload ("Querying support
    // for the protocol", id 31): a terminal with the protocol answers `OK`,
    // one without prints nothing. Not the newer `e=` feature query:
    // Ghostty 1.4 rejects that one.
    "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
    "\x1b]10;?\x07\x1b]11;?\x07",
    "\x1b]4;0;?\x07\x1b]4;1;?\x07\x1b]4;2;?\x07\x1b]4;3;?\x07",
    "\x1b]4;4;?\x07\x1b]4;5;?\x07\x1b]4;6;?\x07\x1b]4;7;?\x07",
    "\x1b]4;8;?\x07\x1b]4;9;?\x07\x1b]4;10;?\x07\x1b]4;11;?\x07",
    "\x1b]4;12;?\x07\x1b]4;13;?\x07\x1b]4;14;?\x07\x1b]4;15;?\x07",
    "\x1b[c",
);

/// How long the query keeps collecting after it was written: terminals
/// answer the trailing DA1 request right after the color replies, so
/// this only matters for terminals that answer neither.
const TIMEOUT: Duration = Duration::from_millis(100);

/// The colors a terminal reported, a key typed while the query ran, and
/// whether it draws the Kitty graphics protocol.
pub(crate) struct Report {
    /// None when nothing usable arrived, so the caller keeps its defaults.
    pub(crate) colors: Option<TerminalColors>,
    /// A key of one byte read while no reply was coming, for the event
    /// loop to handle as the key press it is.
    pub(crate) key: Option<char>,
    /// The terminal answered the graphics protocol's query: it draws real
    /// images (`image_preview`).
    pub(crate) images: bool,
}

/// A terminal color query in flight: the replies reported so far, the
/// bytes read of the reply being collected, and a key read while no
/// reply was coming. It ends on the DA1 reply, a reply for every target,
/// a key, or the timeout.
struct ColorQuery {
    foreground: Option<Rgb>,
    background: Option<Rgb>,
    palette: [Option<Rgb>; 16],
    /// The bytes read since the escape of the reply being collected.
    partial: Vec<u8>,
    key: Option<char>,
    images: bool,
    done: bool,
}

/// Write the query batch and collect its replies, for at most [`TIMEOUT`].
/// The colors are None when the batch cannot be written, as a terminal
/// that cannot be queried reports none.
pub(crate) fn query() -> Report {
    let mut out = io::stdout();
    if out.write_all(TERMINAL_COLOR_QUERY.as_bytes()).is_err() || out.flush().is_err() {
        return Report {
            colors: None,
            key: None,
            images: false,
        };
    }
    let mut query = ColorQuery {
        foreground: None,
        background: None,
        palette: [None; 16],
        partial: Vec::new(),
        key: None,
        images: false,
        done: false,
    };
    let started = Instant::now();
    while !query.done && started.elapsed() < TIMEOUT {
        query.collect(&mut Stdin);
        if !query.done {
            // A reply follows the query within a frame or two.
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Report {
        colors: query.colors(),
        key: query.key,
        images: query.images,
    }
}

impl ColorQuery {
    /// Read the replies `source` holds now, without waiting: a byte only
    /// while a reply is coming in. After each complete reply the next one
    /// is started only by an escape, so a plain key typed after a reply is
    /// not read; and as the escape of a key looks like the start of a
    /// reply until its second byte, the query ends there, keeping what it
    /// read as an escape key for the event loop.
    fn collect(&mut self, mut source: impl ReplySource) {
        while !self.done && reply_coming(&self.partial) {
            let Some(byte) = source.next_byte() else {
                return;
            };
            self.partial.push(byte);
            if let Some(end) = reply_end(&self.partial) {
                let chunk = String::from_utf8_lossy(&self.partial[..end]).into_owned();
                self.partial.clear();
                match noel_tui::parse_terminal_reply(&chunk) {
                    TerminalReply::Graphics {
                        id: 31, ok: true, ..
                    } => {
                        // The query with a payload was answered `OK`: the
                        // terminal draws the protocol's images.
                        self.images = true;
                    }
                    // Another graphics reply, or an error: not the answer.
                    TerminalReply::Graphics { .. } => {}
                    TerminalReply::DeviceAttributes => self.done = true,
                    TerminalReply::Color(target, color) => self.record(target, color),
                    TerminalReply::Other => {}
                }
                self.done |= self.every_target_replied();
                continue;
            }
            if reply_coming(&self.partial) {
                continue;
            }
            // Not a reply. Read alone, a byte that is not an escape is a
            // plain key; an escape, with what follows it, is a key's
            // sequence, of which only the escape is known.
            self.key = Some(match self.partial.as_slice() {
                [byte] if *byte != 0x1b => char::from(*byte),
                _ => '\x1b',
            });
            self.partial.clear();
            self.done = true;
        }
    }

    /// Note a reported color.
    fn record(&mut self, target: OscColorTarget, color: Option<Rgb>) {
        match target {
            OscColorTarget::Foreground => self.foreground = color,
            OscColorTarget::Background => self.background = color,
            OscColorTarget::Palette(index) => {
                if let Some(slot) = self.palette.get_mut(index as usize) {
                    *slot = color;
                }
            }
        }
    }

    /// Whether the default colors and every palette slot were reported.
    fn every_target_replied(&self) -> bool {
        self.foreground.is_some()
            && self.background.is_some()
            && self.palette.iter().all(Option::is_some)
    }

    /// The colors of the replies that arrived.
    fn colors(&self) -> Option<TerminalColors> {
        // Only a palette reported whole is usable, as upstream.
        let palette = self.palette.iter().all(Option::is_some).then(|| {
            self.palette
                .each_ref()
                .map(|color| color.unwrap_or(Rgb::new(0, 0, 0)))
        });
        Some(TerminalColors {
            foreground: self.foreground,
            background: self.background,
            palette,
        })
    }
}

/// Where the query reads from: stdin, or in a test the bytes a terminal
/// would send. `next_byte` returns None when nothing is waiting, so it
/// never blocks and needs no `O_NONBLOCK`.
trait ReplySource {
    fn next_byte(&mut self) -> Option<u8>;
}

/// Stdin, read one byte at a time straight from its descriptor.
///
/// Not through `std::io::stdin`, whose buffer would take the whole reply
/// batch, and any key that arrived with it, out of the terminal's reach:
/// crossterm reads the descriptor itself and would never see them.
struct Stdin;

impl ReplySource for Stdin {
    fn next_byte(&mut self) -> Option<u8> {
        if stdin_waiting() == 0 {
            return None;
        }
        let mut byte = [0u8; 1];
        loop {
            // A byte is waiting, so this returns at once.
            // SAFETY: `byte` is a valid, writable one-byte buffer.
            let read = unsafe { libc::read(libc::STDIN_FILENO, byte.as_mut_ptr().cast(), 1) };
            if read > 0 {
                return Some(byte[0]);
            }
            // A signal arrived between the count and the read: look again.
            if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
    }
}

impl<S: ReplySource> ReplySource for &mut S {
    fn next_byte(&mut self) -> Option<u8> {
        (**self).next_byte()
    }
}

/// How many bytes stdin holds now, without reading them.
fn stdin_waiting() -> usize {
    let mut waiting = 0u32;
    // SAFETY: `waiting` is a valid, writable u32 and FIONREAD only stores
    // the byte count of stdin's buffer in it.
    let ok = unsafe { libc::ioctl(libc::STDIN_FILENO, libc::FIONREAD, &mut waiting) };
    if ok == 0 {
        waiting as usize
    } else {
        0
    }
}

/// Whether the bytes read so far are the start of a reply that has not
/// ended yet, so that more of it may be read: an OSC color reply (`ESC ]`,
/// `10;`, `11;` or `4;<one to three digits>;`, then the color's text up to
/// a BEL or an `ESC \\`), or the DA1 reply (`ESC [ ?`, digits and
/// semicolons, `c`). Once past the head that names its target, the reply
/// is read to its terminator whatever its text.
fn reply_coming(bytes: &[u8]) -> bool {
    // A Kitty graphics reply is an APC, `<ESC>_G...<ESC>\\`: its control
    // data is keys and values (`i=31,e=T,...`) and its message `OK` or an
    // error, so past `_G` every printable byte may be part of it. The
    // `ST` terminator ends it (`ESC \\`), and the escape alone is still
    // the terminator coming in, as for an OSC reply.
    if let Some(rest) = bytes.strip_prefix(b"\x1b_G") {
        // The control data and the message are printable, a space included
        // (an error's text has them); the first other byte must be the
        // terminator coming in.
        return match rest
            .iter()
            .position(|byte| !byte.is_ascii_graphic() && *byte != b' ')
        {
            None => true,
            Some(end) => matches!(&rest[end..], [0x1b] | [0x1b, b'\\']),
        };
    }
    if matches!(bytes, [] | [0x1b] | [0x1b, b'_']) {
        return true;
    }
    if let Some(rest) = bytes.strip_prefix(b"\x1b[") {
        return match rest.strip_prefix(b"?") {
            None => rest.is_empty(),
            Some(digits) => digits.iter().all(|byte| matches!(byte, b'0'..=b'9' | b';')),
        };
    }
    let Some(rest) = bytes.strip_prefix(b"\x1b]") else {
        return matches!(bytes, [] | [0x1b]);
    };
    let text = if let Some(text) = rest
        .strip_prefix(b"10;")
        .or_else(|| rest.strip_prefix(b"11;"))
    {
        text
    } else if let Some(index) = rest.strip_prefix(b"4;") {
        let digits = index
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        match index.get(digits) {
            // The index is still coming in; a fourth digit ends the reply.
            None => return digits <= 3,
            // An index of one to three digits, then its semicolon.
            Some(b';') if (1..=3).contains(&digits) => &index[digits + 1..],
            Some(_) => return false,
        }
    } else {
        // The head is still coming in: the start of `10`, `11` or `4;`.
        return matches!(
            rest,
            [] | [b'1'] | [b'1', b'0'] | [b'1', b'1'] | [b'4'] | [b'4', b';']
        );
    };
    // The color's text: a BEL ends the reply, and an escape ends it only
    // as the `ST` terminator (`ESC \\`). Otherwise the reply is still
    // coming in, or holds a byte the query does not send for.
    match text.iter().position(|byte| matches!(byte, 0x07 | 0x1b)) {
        None => true,
        Some(end) => matches!(&text[end..], [0x07] | [0x1b] | [0x1b, b'\\']),
    }
}

/// The end offset of the first complete reply in `bytes`: an ESC that
/// starts a known reply shape, up to and including its terminator (BEL,
/// ST) or the DA1 reply's final `c`.
fn reply_end(bytes: &[u8]) -> Option<usize> {
    let esc = bytes.iter().position(|byte| *byte == 0x1b)?;
    let rest = &bytes[esc..];
    let bel = rest.iter().position(|byte| *byte == 0x07);
    let st = rest.windows(2).position(|window| window == [0x1b, b'\\']);
    // A Kitty graphics reply is an APC: `<ESC>_G...<ESC>\\`.
    if rest.starts_with(&[0x1b, b'_']) {
        return st.map(|end| esc + end + 2);
    }
    let osc_end = match (bel, st) {
        (Some(bel), Some(st)) => Some(esc + bel.min(st) + 1),
        (Some(bel), None) => Some(esc + bel + 1),
        (None, Some(st)) => Some(esc + st + 2),
        (None, None) => None,
    };
    if let Some(end) = osc_end {
        // An OSC reply only counts when it starts like one.
        return (rest.starts_with(&[0x1b, b']'])).then_some(end);
    }
    if rest.starts_with(&[0x1b, b'[']) {
        return rest[2..]
            .iter()
            .position(|byte| *byte == b'c')
            .map(|end| esc + end + 3);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes as a terminal sends them, one per read.
    struct Terminal(Vec<u8>);

    impl ReplySource for Terminal {
        fn next_byte(&mut self) -> Option<u8> {
            (!self.0.is_empty()).then(|| self.0.remove(0))
        }
    }

    fn query() -> ColorQuery {
        ColorQuery {
            foreground: None,
            background: None,
            palette: [None; 16],
            partial: Vec::new(),
            key: None,
            images: false,
            done: false,
        }
    }

    /// The batch asks whether the terminal draws the Kitty graphics
    /// protocol, by the spec's query with a payload (id 31), before the
    /// DA1 that ends the batch. Not the `e=` feature query: Ghostty 1.4
    /// rejects it.
    #[test]
    fn the_batch_queries_images() {
        let batch = TERMINAL_COLOR_QUERY.as_bytes();
        let query_at = batch
            .windows(33)
            .position(|window| window == b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA")
            .expect("the graphics query is in the batch");
        let da1_at = batch
            .windows(3)
            .position(|window| window == b"\x1b[c")
            .expect("DA1 is in the batch");
        let first_colour = batch
            .windows(5)
            .position(|window| window == b"\x1b]10;")
            .expect("a colour query");
        assert!(
            query_at < first_colour,
            "the graphics query precedes the colours"
        );
        assert!(query_at < da1_at, "and DA1");
        assert!(batch.ends_with(b"\x1b[c"), "DA1 ends the batch");
        assert!(
            !batch.windows(3).any(|window| window == b"e=T"),
            "no feature query"
        );
    }

    /// The bytes a Ghostty 1.4 sent for the batch, byte by byte: the
    /// graphics `OK` right before the DA1, both read, no key taken.
    #[test]
    fn a_ghostty_reply_is_read_in_full() {
        let mut source = Terminal(
            b"\x1b_Gi=31;OK\x1b\\\x1b]10;rgb:ffff/ffff/ffff\x07\x1b]11;rgb:2828/2c2c/3434\x07\x1b]4;0;rgb:1d1d/1f1f/2121\x07\x1b]4;1;rgb:cccc/6666/6666\x07\x1b]4;2;rgb:b5b5/bdbd/6868\x07\x1b]4;3;rgb:f0f0/c6c6/7474\x07\x1b]4;4;rgb:8181/a2a2/bebe\x07\x1b]4;5;rgb:b2b2/9494/bbbb\x07\x1b]4;6;rgb:8a8a/bebe/b7b7\x07\x1b]4;7;rgb:c5c5/c8c8/c6c6\x07\x1b]4;8;rgb:6666/6666/6666\x07\x1b]4;9;rgb:d5d5/4e4e/5353\x07\x1b]4;10;rgb:b9b9/caca/4a4a\x07\x1b]4;11;rgb:e7e7/c5c5/4747\x07\x1b]4;12;rgb:7a7a/a6a6/dada\x07\x1b]4;13;rgb:c3c3/9797/d8d8\x07\x1b]4;14;rgb:7070/c0c0/b1b1\x07\x1b]4;15;rgb:eaea/eaea/eaea\x07\x1b[?62;22;52c"
                .to_vec(),
        );
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "DA1 ends the batch");
        assert!(query.images, "Ghostty answered OK: it draws images");
        assert!(query.key.is_none(), "no key was taken for a reply");
        // Every colour answered, which ends the batch; the DA1 that
        // follows the colours is not read (no reply is, once done).
        assert_eq!(
            source.0, b"\x1b[?62;22;52c",
            "only the DA1 is left: {:?}",
            source.0
        );
        let colors = query.colors().expect("colors");
        assert_eq!(colors.foreground, Some(Rgb::new(0xff, 0xff, 0xff)));
        assert!(colors.palette.is_some(), "the palette, whole");
    }

    /// A terminal without the protocol prints nothing for the graphics
    /// query: the batch still ends on DA1, and images stay off.
    #[test]
    fn without_the_protocol_the_batch_still_ends() {
        let mut source = Terminal(b"\x1b]10;rgb:ffff/ffff/ffff\x07\x1b[?1;2c".to_vec());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done);
        assert!(!query.images);
    }

    /// A feature query's answer (the keys the terminal supports) is not
    /// mistaken for the protocol's `OK`, nor is an error.
    #[test]
    fn only_ok_to_the_payload_query_counts() {
        for reply in [
            "\x1b_Gi=32,e=T,C=1,U=1;OK\x1b\\",
            "\x1b_Gi=31;EINVAL: nope\x1b\\",
        ] {
            // One colour short of the batch's end, then DA1 ends it.
            let mut source =
                Terminal(format!("{reply}\x1b]10;rgb:ffff/ffff/ffff\x07\x1b[?1;2c").into_bytes());
            let mut query = query();
            query.collect(&mut source);
            assert!(query.done, "{reply:?}");
            assert!(!query.images, "{reply:?} is not the answer");
            assert!(source.0.is_empty(), "{reply:?}: every byte read");
        }
    }

    /// The reply is read only while it is coming: a key typed after it is
    /// left for the event loop, as before the graphics query.
    #[test]
    fn a_key_after_the_replies_is_not_taken() {
        let mut source = Terminal(b"\x1b_Gi=31;OK\x1b\\\x1b[?1;2cq".to_vec());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done);
        assert!(query.images);
        assert_eq!(source.0, b"q", "the key is left where crossterm reads it");
    }

    /// The colors a full batch reports, and nothing of it is left over.
    #[test]
    fn collects_the_replies_of_a_batch() {
        let mut source = Terminal(
            concat!(
                "\x1b]10;rgb:ffff/ffff/ffff\x07",
                "\x1b]11;rgb:0000/0000/0000\x07",
                "\x1b]4;0;rgb:0808/0808/0808\x07",
                "\x1b[?62;22c",
            )
            .as_bytes()
            .to_vec(),
        );
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "the DA1 reply ends the batch");
        assert!(source.0.is_empty(), "the whole batch is read");
        assert!(query.key.is_none(), "no key was typed");
        let colors = query.colors().expect("colors reported");
        assert_eq!(colors.foreground, Some(Rgb::new(255, 255, 255)));
        assert_eq!(colors.background, Some(Rgb::new(0, 0, 0)));
        assert_eq!(colors.palette, None, "the palette was not reported whole");
    }

    /// Every target reported ends the batch without a DA1 reply, with the
    /// palette complete, and nothing after it is read.
    #[test]
    fn every_target_reported_ends_the_batch() {
        let mut batch =
            String::from("\x1b]10;rgb:ffff/ffff/ffff\x07\x1b]11;rgb:0000/0000/0000\x07");
        for index in 0..16 {
            batch.push_str(&format!("\x1b]4;{index};rgb:0808/0808/0808\x07"));
        }
        batch.push_str("\x1b[?62;22c");
        let mut source = Terminal(batch.into_bytes());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "the last palette slot ends the batch");
        assert_eq!(
            source.0, b"\x1b[?62;22c",
            "nothing after the batch's end is read"
        );
        let colors = query.colors().expect("colors reported");
        let palette = colors.palette.expect("the palette was reported whole");
        assert!(palette.iter().all(|color| *color == Rgb::new(8, 8, 8)));
    }

    /// A plain key typed while no reply is coming is kept for the event
    /// loop, and nothing after it is read.
    #[test]
    fn a_plain_key_is_kept_for_the_event_loop() {
        let mut source = Terminal(b"a\x1b]10;rgb:ffff/ffff/ffff\x07".to_vec());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "a key ends the query");
        assert_eq!(query.key, Some('a'));
        assert_eq!(query.foreground, None, "nothing was read as a reply");
        assert_eq!(source.0, b"\x1b]10;rgb:ffff/ffff/ffff\x07");
    }

    /// A plain key typed after a reply ends the query as that key, and
    /// nothing after it is read.
    #[test]
    fn a_plain_key_after_a_reply_is_the_key() {
        let mut source =
            Terminal(b"\x1b]10;rgb:ffff/ffff/ffff\x07x\x1b]11;rgb:0000/0000/0000\x07".to_vec());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "a key ends the query");
        assert_eq!(query.foreground, Some(Rgb::new(255, 255, 255)));
        assert_eq!(query.key, Some('x'));
        assert_eq!(
            source.0, b"\x1b]11;rgb:0000/0000/0000\x07",
            "nothing after it is read"
        );
    }

    /// A key's escape sequence typed while no reply is coming is not
    /// taken for a reply: the byte that says so ends the query, and the
    /// event loop gets an escape key.
    #[test]
    fn a_keys_escape_sequence_is_not_taken_for_a_reply() {
        let mut source = Terminal(b"\x1b[A".to_vec());
        let mut query = query();
        query.collect(&mut source);
        assert!(query.done, "it ends the query");
        assert_eq!(query.key, Some('\x1b'), "the event loop gets the escape");
        assert!(
            query.colors() == Some(TerminalColors::default()),
            "no color"
        );
    }

    /// A reply split across reads is parsed once its terminator arrives.
    #[test]
    fn a_reply_split_across_reads_is_parsed() {
        let mut query = query();
        query.collect(Terminal(b"\x1b]11;rgb:0000/0000/".to_vec()));
        assert_eq!(query.background, None, "the reply is not complete yet");
        query.collect(Terminal(b"0000\x07".to_vec()));
        assert_eq!(query.background, Some(Rgb::new(0, 0, 0)));
    }

    /// The replies as collected are what the system theme is generated
    /// from: a dark terminal and a light one are told apart by them.
    #[test]
    fn the_collected_colors_generate_the_system_theme() {
        let theme = |foreground: &str, background: &str| {
            let mut batch = format!("\x1b]10;rgb:{foreground}\x07\x1b]11;rgb:{background}\x07");
            batch.push_str("\x1b[?1;2c");
            let mut source = Terminal(batch.into_bytes());
            let mut query = query();
            query.collect(&mut source);
            assert!(query.done, "the DA1 reply ends the batch");
            let colors = query.colors().expect("colors reported");
            noel_tui::system_theme_palette(&colors, 1.0)
                .map(|(_, appearance)| appearance)
                .expect("a reported background generates a theme")
        };
        assert_eq!(
            theme("ffff/ffff/ffff", "1c1c/1c1c/1c1c"),
            noel_tui::TerminalAppearance::Dark
        );
        assert_eq!(
            theme("0000/0000/0000", "ffff/ffff/ffff"),
            noel_tui::TerminalAppearance::Light
        );
    }

    /// What begins a reply, as a terminal sends one.
    #[test]
    fn only_a_reply_is_read_on() {
        for head in [
            "",
            "\x1b",
            "\x1b]",
            "\x1b]1",
            "\x1b]10",
            "\x1b]10;",
            "\x1b]10;rgb:ffff/ffff/ff",
            "\x1b]10;#1a2b3c",
            "\x1b]10;rgba:ffff/ffff/ffff/ffff",
            "\x1b]10;#ffffff\x1b",
            "\x1b]4",
            "\x1b]4;",
            "\x1b]4;1",
            "\x1b]4;12",
            "\x1b]4;123",
            "\x1b]4;123;",
            "\x1b]4;123;rgb:1/2/3",
            "\x1b[",
            "\x1b[?",
            "\x1b[?6",
            "\x1b[?62;22",
        ] {
            assert!(reply_coming(head.as_bytes()), "{head:?}");
        }
        for head in [
            "x",
            "\r",
            "\x1b[A",
            "\x1bO",
            "\x1b[6n",
            "\x1b]12;",
            "\x1b]104;",
            "\x1b]4;1234;",
            "\x1b]4;1234;x",
            "\x1b]10;#ffffff\x1b[x",
        ] {
            assert!(!reply_coming(head.as_bytes()), "{head:?}");
        }
    }

    /// The reply framing: BEL and ST terminators, DA1, partial tails.
    #[test]
    fn reply_ends_at_the_first_terminator() {
        assert_eq!(reply_end(b"\x1b]10;#ffffff\x07"), Some(13));
        assert_eq!(reply_end(b"\x1b]11;rgb:0/0/0\x1b\\"), Some(16));
        assert_eq!(reply_end(b"\x1b[?62;22c"), Some(9));
        assert_eq!(reply_end(b"\x1b]10;#ff"), None);
        assert_eq!(reply_end(b""), None);
        // A stray BEL before the escape belongs to no reply.
        assert_eq!(reply_end(b"\x07\x1b]10;#ffffff\x07"), Some(14));
    }
}
