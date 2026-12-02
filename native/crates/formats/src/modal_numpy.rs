use super::{format_error, invalid, Error, Result};
use ndarray::{ArrayD, IxDyn, ShapeBuilder};
use ndarray_npy::{ReadNpyExt, ReadableElement};
use num_complex::{Complex32, Complex64};
use serde_json::{json, Value};

const MAX_VALUES: usize = vna_core::modal::MAX_MODAL_VALUES;

pub(super) fn read_array(data: &[u8]) -> Result<Value> {
    let (offset, header_len) = match data {
        [0x93, b'N', b'U', b'M', b'P', b'Y', 1, 0, lo, hi, ..] => {
            (10usize, usize::from(u16::from_le_bytes([*lo, *hi])))
        }
        [0x93, b'N', b'U', b'M', b'P', b'Y', 2 | 3, 0, a, b, c, d, ..] => {
            (12, u32::from_le_bytes([*a, *b, *c, *d]) as usize)
        }
        _ => return Err(invalid()),
    };
    if header_len > 65536 || offset + header_len > data.len() {
        return Err(invalid());
    }
    let (header, payload) = data[offset..].split_at(header_len);
    let header: py_literal::Value = std::str::from_utf8(header)
        .map_err(format_error)?
        .trim()
        .parse()
        .map_err(format_error)?;
    let py_literal::Value::Dict(fields) = header else {
        return Err(invalid());
    };
    let field = |name| {
        fields.iter().find_map(|(key, value)| {
            (key.as_string().map(String::as_str) == Some(name)).then_some(value)
        })
    };
    let Some(py_literal::Value::Tuple(shape)) = field("shape") else {
        return Err(invalid());
    };
    if shape.len() > 8 {
        return Err(invalid());
    }
    let shape = shape
        .iter()
        .map(|dim| {
            let py_literal::Value::Integer(dim) = dim else {
                return Err(invalid());
            };
            dim.to_string().parse::<usize>().map_err(format_error)
        })
        .collect::<Result<Vec<_>>>()?;
    // Bound the shape even when an empty axis makes the total element count zero.
    let span = shape
        .iter()
        .try_fold(1usize, |count, &dim| {
            count.checked_mul(dim.max(1)).filter(|&n| n <= MAX_VALUES)
        })
        .ok_or_else(invalid)?;
    let count = if shape.contains(&0) { 0 } else { span };
    let descriptor = field("descr")
        .and_then(py_literal::Value::as_string)
        .ok_or_else(invalid)?;
    let string_descriptor = parse_string_descriptor(descriptor);
    let size = if let Some((_, item_bytes)) = string_descriptor {
        item_bytes
    } else {
        match descriptor.as_str() {
            "|b1" | "|u1" | "|i1" => 1,
            "<i2" | ">i2" | "<u2" | ">u2" | "<f2" | ">f2" => 2,
            "<f4" | ">f4" | "<i4" | ">i4" | "<u4" | ">u4" => 4,
            "<f8" | ">f8" | "<i8" | ">i8" | "<u8" | ">u8" | "<c8" | ">c8" => 8,
            "<c16" | ">c16" => 16,
            _ => {
                return Err(Error::Invalid(format!(
                    "不支持的模态数组类型：{descriptor}"
                )))
            }
        }
    };
    if span.checked_mul(size).map_or(true, |bytes| bytes > MAX_VALUES * 16)
        || count.checked_mul(size) != Some(payload.len())
    {
        return Err(invalid());
    }
    if let Some((kind, item_bytes)) = string_descriptor {
        let fortran = field("fortran_order")
            .and_then(py_literal::Value::as_boolean)
            .ok_or_else(invalid)?;
        let values = decode_strings(payload, kind, item_bytes)?;
        let array = ArrayD::from_shape_vec(IxDyn(&shape).set_f(fortran), values)
            .map_err(format_error)?;
        return Ok(array_ref_value(&array, |value| json!(value)));
    }
    macro_rules! numeric {
        ($ty:ty) => {
            decode::<$ty>(data, |value| json!(value))
        };
    }
    match descriptor.as_str() {
        "|b1" => numeric!(bool),
        "|u1" => numeric!(u8),
        "|i1" => numeric!(i8),
        "<i2" | ">i2" => numeric!(i16),
        "<u2" | ">u2" => numeric!(u16),
        "<i4" | ">i4" => numeric!(i32),
        "<u4" | ">u4" => numeric!(u32),
        "<i8" | ">i8" => numeric!(i64),
        "<u8" | ">u8" => numeric!(u64),
        "<f4" | ">f4" => numeric!(f32),
        "<f8" | ">f8" => numeric!(f64),
        "<c8" | ">c8" => decode::<Complex32>(data, |value| {
            complex(f64::from(value.re), f64::from(value.im))
        }),
        "<c16" | ">c16" => decode::<Complex64>(data, |value| complex(value.re, value.im)),
        "<f2" | ">f2" => {
            let fortran = field("fortran_order")
                .and_then(py_literal::Value::as_boolean)
                .ok_or_else(invalid)?;
            let order = if descriptor == "<f2" {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            let values = payload
                .chunks_exact(2)
                .map(|pair| binary16(order([pair[0], pair[1]])))
                .collect();
            let array = ArrayD::from_shape_vec(IxDyn(&shape).set_f(fortran), values)
                .map_err(format_error)?;
            Ok(array_value(array, |value| json!(value)))
        }
        _ => Err(invalid()),
    }
}

#[derive(Clone, Copy)]
enum StringKind {
    UnicodeLe,
    UnicodeBe,
    Bytes,
}

fn parse_string_descriptor(descriptor: &str) -> Option<(StringKind, usize)> {
    let bytes = descriptor.as_bytes();
    if bytes.len() < 3 {
        return None;
    }
    let kind = match (bytes[0], bytes[1]) {
        (b'<' | b'|' | b'=', b'U') => StringKind::UnicodeLe,
        (b'>', b'U') => StringKind::UnicodeBe,
        (b'|' | b'<' | b'>' | b'=', b'S') => StringKind::Bytes,
        _ => return None,
    };
    let count: usize = descriptor[2..].parse().ok()?;
    if count == 0 {
        return None;
    }
    let item_bytes = match kind {
        StringKind::UnicodeLe | StringKind::UnicodeBe => count.checked_mul(4)?,
        StringKind::Bytes => count,
    };
    Some((kind, item_bytes))
}

fn decode_strings(payload: &[u8], kind: StringKind, item_bytes: usize) -> Result<Vec<String>> {
    let mut values = Vec::with_capacity(payload.len() / item_bytes);
    for chunk in payload.chunks_exact(item_bytes) {
        let text = match kind {
            StringKind::Bytes => {
                let end = chunk
                    .iter()
                    .rposition(|&byte| byte != 0)
                    .map_or(0, |index| index + 1);
                let slice = &chunk[..end];
                match std::str::from_utf8(slice) {
                    Ok(valid) => valid.to_owned(),
                    Err(_) => slice.iter().map(|&byte| char::from(byte)).collect(),
                }
            }
            StringKind::UnicodeLe | StringKind::UnicodeBe => {
                let order = match kind {
                    StringKind::UnicodeLe => u32::from_le_bytes,
                    StringKind::UnicodeBe => u32::from_be_bytes,
                    StringKind::Bytes => unreachable!(),
                };
                let code_points: Vec<u32> = chunk
                    .chunks_exact(4)
                    .map(|quad| order([quad[0], quad[1], quad[2], quad[3]]))
                    .collect();
                let end = code_points
                    .iter()
                    .rposition(|&code| code != 0)
                    .map_or(0, |index| index + 1);
                code_points[..end]
                    .iter()
                    .map(|&code| char::from_u32(code).ok_or_else(invalid))
                    .collect::<Result<String>>()?
            }
        };
        values.push(text);
    }
    Ok(values)
}

fn array_ref_value<T>(array: &ArrayD<T>, convert: impl Fn(&T) -> Value) -> Value {
    let mut values = array.iter();
    nested(array.shape(), &mut values, &convert)
}

fn binary16(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1. } else { -1. };
    let exponent = i32::from((bits >> 10) & 31);
    let fraction = f64::from(bits & 1023);
    sign * match exponent {
        0 => fraction * 2_f64.powi(-24),
        31 if fraction == 0. => f64::INFINITY,
        31 => f64::NAN,
        _ => (1024. + fraction) * 2_f64.powi(exponent - 25),
    }
}

fn complex(real: f64, imaginary: f64) -> Value {
    if real.is_finite() && imaginary.is_finite() {
        json!([real, imaginary])
    } else {
        Value::Null
    }
}

fn decode<T: ReadableElement + Copy>(data: &[u8], convert: impl Fn(T) -> Value) -> Result<Value> {
    let array = ArrayD::<T>::read_npy(data).map_err(format_error)?;
    Ok(array_value(array, convert))
}

fn array_value<T: Copy>(array: ArrayD<T>, convert: impl Fn(T) -> Value) -> Value {
    let mut values = array.iter().copied();
    nested(array.shape(), &mut values, &convert)
}

fn nested<T>(
    shape: &[usize],
    values: &mut impl Iterator<Item = T>,
    convert: &impl Fn(T) -> Value,
) -> Value {
    if let Some((&count, dimensions)) = shape.split_first() {
        return Value::Array(
            (0..count)
                .map(|_| nested(dimensions, values, convert))
                .collect(),
        );
    }
    values.next().map_or(Value::Null, convert)
}
