//! LSL channel formats as they appear in XDF stream headers.

/// The value type of every channel of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelFormat {
    /// 32-bit float.
    Float32,
    /// 64-bit float.
    Double64,
    /// 8-bit signed integer.
    Int8,
    /// 16-bit signed integer.
    Int16,
    /// 32-bit signed integer.
    Int32,
    /// 64-bit signed integer.
    Int64,
    /// Variable-length string (marker streams).
    String,
}

impl ChannelFormat {
    /// Parses the `<channel_format>` text of a stream header.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "float32" => Self::Float32,
            "double64" => Self::Double64,
            "int8" => Self::Int8,
            "int16" => Self::Int16,
            "int32" => Self::Int32,
            "int64" => Self::Int64,
            "string" => Self::String,
            _ => return None,
        })
    }

    /// Bytes per value, or `None` for strings (variable length).
    pub fn value_size(self) -> Option<usize> {
        match self {
            Self::Int8 => Some(1),
            Self::Int16 => Some(2),
            Self::Float32 | Self::Int32 => Some(4),
            Self::Double64 | Self::Int64 => Some(8),
            Self::String => None,
        }
    }

    /// `true` for every format except strings.
    pub fn is_numeric(self) -> bool {
        self != Self::String
    }

    /// The name used in XDF/LSL headers.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Double64 => "double64",
            Self::Int8 => "int8",
            Self::Int16 => "int16",
            Self::Int32 => "int32",
            Self::Int64 => "int64",
            Self::String => "string",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_every_format() {
        for f in [
            ChannelFormat::Float32,
            ChannelFormat::Double64,
            ChannelFormat::Int8,
            ChannelFormat::Int16,
            ChannelFormat::Int32,
            ChannelFormat::Int64,
            ChannelFormat::String,
        ] {
            assert_eq!(ChannelFormat::parse(f.as_str()), Some(f));
        }
        assert_eq!(ChannelFormat::parse("float16"), None);
    }
}
