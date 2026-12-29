//! Minimal zero-dependency protobuf wire decoder for Antigravity SQLite blobs.

use std::collections::HashMap;

use anyhow::{bail, Result};

#[derive(Debug, Clone)]
pub enum WireValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

pub type Fields<'a> = HashMap<u64, Vec<WireValue<'a>>>;

pub fn varint(blob: &[u8], mut offset: usize) -> Result<(u64, usize)> {
    let mut number = 0u64;
    for shift in (0..70u32).step_by(7) {
        let Some(&byte) = blob.get(offset) else {
            bail!("truncated varint");
        };
        offset += 1;
        number |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return Ok((number, offset));
        }
    }
    bail!("invalid varint")
}

pub fn fields(blob: &[u8]) -> Result<Fields<'_>> {
    let mut offset = 0usize;
    let mut result: Fields<'_> = HashMap::new();
    while offset < blob.len() {
        let (tag_wire, next) = varint(blob, offset)?;
        offset = next;
        let tag = tag_wire / 8;
        let wire = tag_wire % 8;
        let value = match wire {
            0 => {
                let (v, next) = varint(blob, offset)?;
                offset = next;
                WireValue::Varint(v)
            }
            2 => {
                let (size, next) = varint(blob, offset)?;
                offset = next;
                let end = offset
                    .checked_add(size as usize)
                    .filter(|&e| e <= blob.len());
                let Some(end) = end else {
                    bail!("truncated protobuf field");
                };
                let slice = &blob[offset..end];
                offset = end;
                WireValue::Bytes(slice)
            }
            1 | 5 => {
                let size = if wire == 1 { 8 } else { 4 };
                let end = offset.checked_add(size).filter(|&e| e <= blob.len());
                let Some(end) = end else {
                    bail!("truncated protobuf field");
                };
                offset = end;
                WireValue::Fixed
            }
            _ => bail!("unsupported protobuf wire type {wire}"),
        };
        result.entry(tag).or_default().push(value);
    }
    Ok(result)
}

pub fn first_varint(values: &Fields<'_>, key: u64) -> u64 {
    values
        .get(&key)
        .and_then(|list| {
            list.iter().find_map(|v| match v {
                WireValue::Varint(n) => Some(*n),
                _ => None,
            })
        })
        .unwrap_or(0)
}

pub fn first_bytes<'a>(values: &Fields<'a>, key: u64) -> &'a [u8] {
    values
        .get(&key)
        .and_then(|list| {
            list.iter().find_map(|v| match v {
                WireValue::Bytes(b) => Some(*b),
                _ => None,
            })
        })
        .unwrap_or(&[])
}

pub fn message<'a>(values: &Fields<'a>, key: u64) -> Result<Fields<'a>> {
    let raw = first_bytes(values, key);
    if raw.is_empty() {
        Ok(HashMap::new())
    } else {
        fields(raw)
    }
}

pub fn string(values: &Fields<'_>, key: u64) -> String {
    let raw = first_bytes(values, key);
    if raw.is_empty() {
        String::new()
    } else {
        String::from_utf8_lossy(raw).trim().to_string()
    }
}

pub fn proto_time(values: &Fields<'_>) -> Option<f64> {
    let seconds = first_varint(values, 1);
    if (1_000_000_001..4_200_000_000).contains(&seconds) {
        let nanos = first_varint(values, 2);
        Some(seconds as f64 + (nanos as f64 / 1_000_000_000.0))
    } else {
        None
    }
}

pub fn packed_varints(values: &Fields<'_>, key: u64) -> Result<Vec<u64>> {
    let mut out = Vec::new();
    let Some(list) = values.get(&key) else {
        return Ok(out);
    };
    for item in list {
        match item {
            WireValue::Varint(n) => out.push(*n),
            WireValue::Bytes(bytes) => {
                let mut offset = 0usize;
                while offset < bytes.len() {
                    let (n, next) = varint(bytes, offset)?;
                    offset = next;
                    out.push(n);
                }
            }
            WireValue::Fixed => {}
        }
    }
    Ok(out)
}
