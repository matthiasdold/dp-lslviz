//! A minimal pickle **writer** for one flat `dict`: exactly what Python's
//! `logging.handlers.SocketHandler` sends, nothing more.
//!
//! Pickle is Python's own serialisation format, a tiny stack-machine
//! language: one-byte opcodes, each followed by its argument. We only ever
//! *produce* it (never parse it), with these opcodes of protocol 2:
//!
//! ```text
//! 80 02      PROTO 2           } EMPTY_DICT      ( MARK
//! X len str  BINUNICODE (u32 little-endian length, UTF-8)
//! J i32      BININT            8a n bytes  LONG1 (little-endian two's complement)
//! G f64      BINFLOAT (big-endian)             N NONE
//! u          SETITEMS (pairs since MARK into the dict)       . STOP
//! ```

/// A value in the record dict.
#[derive(Clone, Copy, Debug)]
pub enum Value<'a> {
    None,
    Str(&'a str),
    Int(i64),
    Float(f64),
}

/// Appends the pickle of `{key: value, ...}` to `out`.
pub fn write_dict(items: &[(&str, Value<'_>)], out: &mut Vec<u8>) {
    out.extend_from_slice(&[0x80, 2, b'}', b'(']);
    for (key, value) in items {
        write_str(key, out);
        match *value {
            Value::None => out.push(b'N'),
            Value::Str(s) => write_str(s, out),
            Value::Int(i) => match i32::try_from(i) {
                Ok(small) => {
                    out.push(b'J');
                    out.extend_from_slice(&small.to_le_bytes());
                }
                Err(_) => {
                    out.extend_from_slice(&[0x8a, 8]);
                    out.extend_from_slice(&i.to_le_bytes());
                }
            },
            Value::Float(f) => {
                out.push(b'G');
                out.extend_from_slice(&f.to_be_bytes());
            }
        }
    }
    out.extend_from_slice(b"u.");
}

fn write_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'X');
    // A log message over 4 GB cannot occur; saturate rather than panic.
    let len = u32::try_from(s.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&s.as_bytes()[..len as usize]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_bytes_of_a_small_dict() {
        let mut out = Vec::new();
        write_dict(
            &[
                ("a", Value::Int(1)),
                ("b", Value::None),
                ("c", Value::Str("é")),
                ("d", Value::Float(0.5)),
                ("e", Value::Int(1 << 40)),
            ],
            &mut out,
        );
        #[rustfmt::skip]
        let expected: Vec<u8> = [
            &[0x80, 2, b'}', b'('][..],
            b"X\x01\0\0\0a", b"J\x01\0\0\0",
            b"X\x01\0\0\0b", b"N",
            b"X\x01\0\0\0c", b"X\x02\0\0\0\xc3\xa9",
            b"X\x01\0\0\0d", b"G\x3f\xe0\0\0\0\0\0\0",
            b"X\x01\0\0\0e", b"\x8a\x08\0\0\0\0\0\x01\0\0",
            b"u.",
        ]
        .concat();
        assert_eq!(out, expected);
    }

    #[test]
    fn negative_numbers() {
        let mut out = Vec::new();
        write_dict(
            &[("n", Value::Int(-2)), ("m", Value::Int(-(1 << 40)))],
            &mut out,
        );
        assert!(out.windows(5).any(|w| w == b"J\xfe\xff\xff\xff"));
        let big = (-(1i64 << 40)).to_le_bytes();
        assert!(
            out.windows(10)
                .any(|w| w[..2] == [0x8a, 8] && w[2..] == big)
        );
    }
}
