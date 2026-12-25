//! A streaming pass over `.claude.json` that keeps one thing: the top-level `oauthAccount`
//! object. The rest of the file (projects, histories) can be many megabytes; it is checked for
//! being JSON as it goes by, in one 32 KB buffer, and never held.
//!
//! What is accepted is what `serde_json` accepts when it reads that one field and ignores the
//! others: the whole file is one JSON value with nothing but white space after it, and a second
//! top-level `oauthAccount` refuses the file (no first-wins, no last-wins). Escapes in a skipped
//! string are checked for their form only, and its bytes are not checked for being UTF-8, as
//! there. Inside `oauthAccount` the last of two equal keys wins, as in any [`Value`].
//!
//! Stricter than that, so that what is held stays bounded: the file is an object,
//! `oauthAccount` is at most [`MAX_ACCOUNT`] bytes, and nothing nests deeper than
//! [`MAX_DEPTH`].

use serde_json::Value;
use std::io::{BufRead, BufReader, ErrorKind, Read};

/// How much of the file is in memory at once.
const BUFFER: usize = 32 << 10;
/// `oauthAccount` is a handful of ids and labels.
const MAX_ACCOUNT: usize = 64 << 10;
/// A top-level key longer than this, as written, is not `oauthAccount`.
const MAX_KEY: usize = 1 << 10;
/// Open objects and arrays inside one top-level value.
const MAX_DEPTH: usize = 1 << 10;

/// Why is not told apart: the file is no record.
struct Refused;

type Step<T> = Result<T, Refused>;

/// The file's `oauthAccount`, when the file is a JSON object that holds exactly one and it is an
/// object.
pub(super) fn oauth_account(file: impl Read) -> Option<Value> {
    Scanner {
        input: BufReader::with_capacity(BUFFER, file),
        kept: Vec::new(),
        keep: 0,
    }
    .record()
    .ok()
    .flatten()
}

struct Scanner<R> {
    input: BufReader<R>,
    /// The bytes of the key or of the account being passed over.
    kept: Vec<u8>,
    /// Up to how many of them to keep; 0: none.
    keep: usize,
}

impl<R: Read> Scanner<R> {
    /// What is buffered, read anew when all of it was taken; empty at the end of the file.
    fn buffered(&mut self) -> Step<&[u8]> {
        loop {
            match self.input.fill_buf() {
                Ok(_) => return Ok(self.input.buffer()),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(Refused),
            }
        }
    }

    /// Passes over `n` buffered bytes.
    fn take(&mut self, n: usize) {
        if self.keep > 0 {
            // one more than may be kept, which is how too many is known
            let room = (self.keep + 1).saturating_sub(self.kept.len());
            self.kept
                .extend_from_slice(&self.input.buffer()[..n.min(room)]);
        }
        self.input.consume(n);
    }

    fn peek(&mut self) -> Step<Option<u8>> {
        Ok(self.buffered()?.first().copied())
    }

    fn next(&mut self) -> Step<u8> {
        let byte = self.peek()?.ok_or(Refused)?;
        self.take(1);
        Ok(byte)
    }

    fn expect(&mut self, byte: u8) -> Step<()> {
        if self.next()? == byte {
            Ok(())
        } else {
            Err(Refused)
        }
    }

    /// Passes over every byte `while_` holds for; says how many there were.
    fn run(&mut self, while_: impl Fn(u8) -> bool) -> Step<usize> {
        let mut count = 0;
        loop {
            let buffer = self.buffered()?;
            let length = buffer.len();
            let n = buffer.iter().position(|&b| !while_(b)).unwrap_or(length);
            self.take(n);
            count += n;
            if n < length || length == 0 {
                return Ok(count);
            }
        }
    }

    fn space(&mut self) -> Step<()> {
        self.run(|b| matches!(b, b' ' | b'\n' | b'\t' | b'\r'))?;
        Ok(())
    }

    /// The next byte that is not white space, not yet taken.
    fn upcoming(&mut self) -> Step<u8> {
        self.space()?;
        self.peek()?.ok_or(Refused)
    }

    fn string(&mut self) -> Step<()> {
        self.expect(b'"')?;
        loop {
            self.run(|b| b >= 0x20 && b != b'"' && b != b'\\')?;
            match self.next()? {
                b'"' => return Ok(()),
                b'\\' => match self.next()? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                    b'u' => {
                        for _ in 0..4 {
                            if !self.next()?.is_ascii_hexdigit() {
                                return Err(Refused);
                            }
                        }
                    }
                    _ => return Err(Refused),
                },
                // a control character
                _ => return Err(Refused),
            }
        }
    }

    /// Passes over a string that has to be text, at any length: as [`Self::string`], and its
    /// UTF-8 and surrogate pairs are checked as it goes by.
    fn text(&mut self) -> Step<()> {
        self.expect(b'"')?;
        loop {
            self.run(|b| (0x20..0x80).contains(&b) && b != b'"' && b != b'\\')?;
            match self.next()? {
                b'"' => return Ok(()),
                b'\\' => match self.next()? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                    b'u' => match self.code_unit()? {
                        // a high surrogate is followed by an escaped low one
                        0xD800..=0xDBFF => {
                            self.word(br"\u")?;
                            if !matches!(self.code_unit()?, 0xDC00..=0xDFFF) {
                                return Err(Refused);
                            }
                        }
                        0xDC00..=0xDFFF => return Err(Refused),
                        _ => {}
                    },
                    _ => return Err(Refused),
                },
                first @ 0x80.. => self.character(first)?,
                // a control character
                _ => return Err(Refused),
            }
        }
    }

    /// The four hex digits of a `\u` escape.
    fn code_unit(&mut self) -> Step<u32> {
        (0..4).try_fold(0, |unit, _| {
            let digit = char::from(self.next()?).to_digit(16).ok_or(Refused)?;
            Ok(unit * 16 + digit)
        })
    }

    /// The rest of a character of more than one byte, `first` taken: it has to be UTF-8.
    fn character(&mut self, first: u8) -> Step<()> {
        let length = match first {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return Err(Refused),
        };
        let mut bytes = [first, 0, 0, 0];
        for byte in &mut bytes[1..length] {
            *byte = self.next()?;
        }
        std::str::from_utf8(&bytes[..length]).map_err(|_| Refused)?;
        Ok(())
    }

    fn digits(&mut self) -> Step<()> {
        match self.run(|b| b.is_ascii_digit())? {
            0 => Err(Refused),
            _ => Ok(()),
        }
    }

    fn number(&mut self) -> Step<()> {
        if self.peek()? == Some(b'-') {
            self.take(1);
        }
        // nothing may follow a leading zero; whoever reads on refuses a digit there
        if self.peek()? == Some(b'0') {
            self.take(1);
        } else {
            self.digits()?;
        }
        if self.peek()? == Some(b'.') {
            self.take(1);
            self.digits()?;
        }
        if matches!(self.peek()?, Some(b'e' | b'E')) {
            self.take(1);
            if matches!(self.peek()?, Some(b'+' | b'-')) {
                self.take(1);
            }
            self.digits()?;
        }
        Ok(())
    }

    fn word(&mut self, word: &[u8]) -> Step<()> {
        word.iter().try_for_each(|&b| self.expect(b))
    }

    /// A key inside a skipped value, and its colon.
    fn skipped_key(&mut self) -> Step<()> {
        self.space()?;
        self.string()?;
        self.space()?;
        self.expect(b':')
    }

    /// Passes over one value of any kind. A loop, not a recursion: `open` holds what closes
    /// each object and array not yet closed.
    fn value(&mut self) -> Step<()> {
        let mut open = Vec::new();
        loop {
            match self.upcoming()? {
                first @ (b'{' | b'[') => {
                    self.take(1);
                    let close = if first == b'{' { b'}' } else { b']' };
                    if self.upcoming()? == close {
                        self.take(1);
                    } else {
                        if open.len() == MAX_DEPTH {
                            return Err(Refused);
                        }
                        open.push(close);
                        if close == b'}' {
                            self.skipped_key()?;
                        }
                        continue;
                    }
                }
                b'"' => self.string()?,
                b'-' | b'0'..=b'9' => self.number()?,
                b't' => self.word(b"true")?,
                b'f' => self.word(b"false")?,
                b'n' => self.word(b"null")?,
                _ => return Err(Refused),
            }
            // a value ended: close all that ends with it
            loop {
                let Some(&close) = open.last() else {
                    return Ok(());
                };
                match self.upcoming()? {
                    b',' => {
                        self.take(1);
                        if close == b'}' {
                            self.skipped_key()?;
                        }
                        break;
                    }
                    b if b == close => {
                        self.take(1);
                        open.pop();
                    }
                    _ => return Err(Refused),
                }
            }
        }
    }

    /// Runs `pass`, keeping up to `limit` bytes of what it passes over; `None`: there were more.
    fn keeping(&mut self, limit: usize, pass: fn(&mut Self) -> Step<()>) -> Step<Option<&[u8]>> {
        self.kept.clear();
        self.keep = limit;
        let passed = pass(self);
        self.keep = 0;
        passed?;
        Ok((self.kept.len() <= limit).then_some(self.kept.as_slice()))
    }

    /// Reads a top-level key and says whether it is `oauthAccount`, however it is written.
    fn is_account_key(&mut self) -> Step<bool> {
        // a key that is read has to be text, however long it is
        let Some(key) = self.keeping(MAX_KEY, Self::text)? else {
            return Ok(false);
        };
        if key.is_ascii() && !key.contains(&b'\\') {
            return Ok(key == br#""oauthAccount""#);
        }
        // escapes are undone
        let key: String = serde_json::from_slice(key).map_err(|_| Refused)?;
        Ok(key == "oauthAccount")
    }

    fn record(&mut self) -> Step<Option<Value>> {
        self.space()?;
        self.expect(b'{')?;
        let mut account = None;
        if self.upcoming()? != b'}' {
            loop {
                self.space()?;
                let ours = self.is_account_key()?;
                self.space()?;
                self.expect(b':')?;
                if !ours {
                    self.value()?;
                } else if account.is_some() || self.upcoming()? != b'{' {
                    // a second one, or one that is no object: either way no record
                    return Err(Refused);
                } else {
                    let bytes = self.keeping(MAX_ACCOUNT, Self::value)?.ok_or(Refused)?;
                    account = Some(serde_json::from_slice(bytes).map_err(|_| Refused)?);
                }
                match self.upcoming()? {
                    b',' => self.take(1),
                    b'}' => break,
                    _ => return Err(Refused),
                }
            }
        }
        self.take(1);
        self.space()?;
        match self.peek()? {
            None => Ok(account),
            Some(_) => Err(Refused),
        }
    }
}
