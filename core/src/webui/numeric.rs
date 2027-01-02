use super::Error;

const DECIMAL_ZEROS: &[u16] = &[
    0x0030, 0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
    0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80,
    0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
    0xFF10,
];

fn decimal_digit(unit: u16) -> Option<u32> {
    DECIMAL_ZEROS.iter().find_map(|zero| {
        let offset = unit.checked_sub(*zero)?;
        (offset < 10).then_some(u32::from(offset))
    })
}

fn split_sign(units: &[u16]) -> (bool, usize) {
    match units.first().copied() {
        Some(0x2D) => (true, 1),
        Some(0x2B) => (false, 1),
        _ => (false, 0),
    }
}

pub(crate) fn parse_int(text: &str) -> Result<i32, Error> {
    match i32::try_from(parse_long(text)?) {
        Ok(value) => Ok(value),
        Err(_) => Err(Error::InvalidInteger),
    }
}

pub(crate) fn parse_long(text: &str) -> Result<i64, Error> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let (negative, start) = split_sign(&units);
    let digits = units
        .get(start..)
        .filter(|digits| !digits.is_empty())
        .ok_or(Error::InvalidInteger)?;
    let mut value = 0_i64;
    for &unit in digits {
        let digit = i64::from(decimal_digit(unit).ok_or(Error::InvalidInteger)?);
        value = value
            .checked_mul(10)
            .and_then(|n| n.checked_add(if negative { -digit } else { digit }))
            .ok_or(Error::InvalidInteger)?;
    }
    Ok(value)
}
