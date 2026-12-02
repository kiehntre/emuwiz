//! Reading what a person types into the workshop.

/// Bytes typed as hex pairs, with or without spaces or a `0x` prefix:
/// `41 42 43`, `414243`, `0x41,0x42`. `None` for anything else, including
/// an odd number of digits or nothing at all.
pub fn parse_bytes(text: &str) -> Option<Vec<u8>> {
    let mut digits = String::new();
    for token in text.split(|c: char| c.is_whitespace() || c == ',') {
        let token = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        digits.push_str(token);
    }
    if digits.is_empty()
        || !digits.len().is_multiple_of(2)
        || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_bytes;

    #[test]
    fn accepts_the_usual_ways_of_writing_bytes() {
        for text in ["41 42 43", "414243", "0x41,0x42 0x43", " 41\t42 43 "] {
            assert_eq!(parse_bytes(text), Some(vec![0x41, 0x42, 0x43]), "{text}");
        }
        assert_eq!(parse_bytes("ff"), Some(vec![0xFF]));
    }

    #[test]
    fn refuses_anything_that_is_not_whole_hex_bytes() {
        for text in ["", "  ", "4", "414", "4G", "0x", "+1", "é1"] {
            assert_eq!(parse_bytes(text), None, "{text}");
        }
    }
}
