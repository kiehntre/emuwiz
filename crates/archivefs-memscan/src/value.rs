//! Value types and decoding.

use crate::region::ByteOrder;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
}

impl ValueType {
    pub const fn width(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::U64 | Self::I64 | Self::F64 => 8,
        }
    }

    /// The default alignment: the type's own width.
    pub const fn natural_alignment(self) -> usize {
        self.width()
    }

    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    pub const fn is_signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::F32 | Self::F64
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    F32(f32),
    F64(f64),
}

macro_rules! decode_as {
    ($bytes:expr, $order:expr, $ty:ty, $variant:ident) => {{
        let array: [u8; std::mem::size_of::<$ty>()] = $bytes.try_into().ok()?;
        match $order {
            ByteOrder::Little => Some(Value::$variant(<$ty>::from_le_bytes(array))),
            ByteOrder::Big => Some(Value::$variant(<$ty>::from_be_bytes(array))),
            ByteOrder::Unknown => None,
        }
    }};
}

impl Value {
    pub const fn value_type(&self) -> ValueType {
        match self {
            Self::U8(_) => ValueType::U8,
            Self::I8(_) => ValueType::I8,
            Self::U16(_) => ValueType::U16,
            Self::I16(_) => ValueType::I16,
            Self::U32(_) => ValueType::U32,
            Self::I32(_) => ValueType::I32,
            Self::U64(_) => ValueType::U64,
            Self::I64(_) => ValueType::I64,
            Self::F32(_) => ValueType::F32,
            Self::F64(_) => ValueType::F64,
        }
    }

    /// Decodes `bytes` (exactly `ty.width()` long). Multi-byte types need a
    /// known byte order; single bytes ignore it.
    pub fn decode(ty: ValueType, bytes: &[u8], order: ByteOrder) -> Option<Self> {
        if bytes.len() != ty.width() {
            return None;
        }
        match ty {
            ValueType::U8 => Some(Self::U8(bytes[0])),
            ValueType::I8 => Some(Self::I8(i8::from_ne_bytes([bytes[0]]))),
            ValueType::U16 => decode_as!(bytes, order, u16, U16),
            ValueType::I16 => decode_as!(bytes, order, i16, I16),
            ValueType::U32 => decode_as!(bytes, order, u32, U32),
            ValueType::I32 => decode_as!(bytes, order, i32, I32),
            ValueType::U64 => decode_as!(bytes, order, u64, U64),
            ValueType::I64 => decode_as!(bytes, order, i64, I64),
            ValueType::F32 => decode_as!(bytes, order, f32, F32),
            ValueType::F64 => decode_as!(bytes, order, f64, F64),
        }
    }

    /// The integer value, for integer types.
    pub const fn as_i128(&self) -> Option<i128> {
        match *self {
            Self::U8(v) => Some(v as i128),
            Self::I8(v) => Some(v as i128),
            Self::U16(v) => Some(v as i128),
            Self::I16(v) => Some(v as i128),
            Self::U32(v) => Some(v as i128),
            Self::I32(v) => Some(v as i128),
            Self::U64(v) => Some(v as i128),
            Self::I64(v) => Some(v as i128),
            Self::F32(_) | Self::F64(_) => None,
        }
    }

    /// The numeric value as `f64`, for float types.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F32(v) => Some(f64::from(v)),
            Self::F64(v) => Some(v),
            _ => None,
        }
    }

    /// The raw bit pattern, zero-extended. Used for exact bitwise float compares.
    pub fn to_bits(&self) -> u64 {
        match *self {
            Self::U8(v) => u64::from(v),
            Self::I8(v) => u64::from(v.cast_unsigned()),
            Self::U16(v) => u64::from(v),
            Self::I16(v) => u64::from(v.cast_unsigned()),
            Self::U32(v) => u64::from(v),
            Self::I32(v) => u64::from(v.cast_unsigned()),
            Self::U64(v) => v,
            Self::I64(v) => v.cast_unsigned(),
            Self::F32(v) => u64::from(v.to_bits()),
            Self::F64(v) => v.to_bits(),
        }
    }
}
