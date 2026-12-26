//! Decodificación de los valores estructurados de Chromium usados por React Query.
//! No ejecuta JavaScript ni abre la base de LevelDB.
use super::*;

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    refs: Vec<Value>,
}
impl Decoder<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }
    fn varint(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            n |= ((b & 127) as u64).checked_shl(shift)?;
            if b & 128 == 0 {
                return Some(n);
            }
        }
        None
    }
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let end = self.pos.checked_add(len)?;
        let b = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(b)
    }
    fn peek(&mut self) -> Option<u8> {
        while self.bytes.get(self.pos) == Some(&0) {
            self.pos += 1;
        }
        self.bytes.get(self.pos).copied()
    }
    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 256 {
            return None;
        }
        self.peek()?;
        let tag = self.byte()?;
        Some(match tag {
            b'_' | b'0' | b'-' => Value::Null,
            b'T' => json!(true),
            b'F' => json!(false),
            b'I' => {
                let n = self.varint()? as u32;
                json!(((n >> 1) as i32) ^ -((n & 1) as i32))
            }
            b'U' => json!(self.varint()? as u32),
            b'N' => {
                let bytes: [u8; 8] = self.take(8)?.try_into().ok()?;
                json!(f64::from_le_bytes(bytes))
            }
            b'"' | b'S' | b'c' => {
                let len = usize::try_from(self.varint()?).ok()?;
                let bytes = self.take(len)?;
                json!(if tag == b'c' {
                    if len % 2 != 0 {
                        return None;
                    }
                    String::from_utf16_lossy(
                        &bytes
                            .chunks_exact(2)
                            .map(|b| u16::from_le_bytes([b[0], b[1]]))
                            .collect::<Vec<_>>(),
                    )
                } else if tag == b'"' {
                    bytes.iter().map(|b| char::from(*b)).collect()
                } else {
                    String::from_utf8_lossy(bytes).into_owned()
                })
            }
            b'^' => {
                let id = self.varint()? as usize;
                self.refs.get(id)?.clone()
            }
            b'o' => {
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let mut map = serde_json::Map::new();
                let mut count = 0;
                while self.peek()? != b'{' {
                    let key = self.value(depth + 1)?;
                    let v = self.value(depth + 1)?;
                    map.insert(text(&key), v);
                    count += 1;
                }
                self.byte()?;
                if self.varint()? != count {
                    return None;
                }
                let v = Value::Object(map);
                self.refs[id] = v.clone();
                v
            }
            b'A' => {
                let len = usize::try_from(self.varint()?).ok()?;
                if len > self.bytes.len() {
                    return None;
                }
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let mut a = Vec::with_capacity(len);
                for _ in 0..len {
                    a.push(self.value(depth + 1)?);
                }
                let mut props = 0;
                while self.peek()? != b'$' {
                    self.value(depth + 1)?;
                    self.value(depth + 1)?;
                    props += 1;
                }
                self.byte()?;
                if self.varint()? != props || self.varint()? != len as u64 {
                    return None;
                }
                let v = json!(a);
                self.refs[id] = v.clone();
                v
            }
            b'a' => {
                let len = usize::try_from(self.varint()?).ok()?;
                if len > self.bytes.len() {
                    return None;
                }
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let mut a = vec![Value::Null; len];
                let mut count = 0;
                while self.peek()? != b'@' {
                    let k = self.value(depth + 1)?;
                    let v = self.value(depth + 1)?;
                    if let Ok(i) = text(&k).parse::<usize>() {
                        if i < len {
                            a[i] = v;
                        }
                    }
                    count += 1;
                }
                self.byte()?;
                if self.varint()? != count || self.varint()? != len as u64 {
                    return None;
                }
                let v = json!(a);
                self.refs[id] = v.clone();
                v
            }
            b'D' => {
                let b: [u8; 8] = self.take(8)?.try_into().ok()?;
                let v = json!(f64::from_le_bytes(b));
                self.refs.push(v.clone());
                v
            }
            b';' | b'\'' => {
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let mut items = vec![];
                let end = if tag == b';' { b':' } else { b',' };
                while self.peek()? != end {
                    items.push(self.value(depth + 1)?);
                }
                self.byte()?;
                if self.varint()? != items.len() as u64 {
                    return None;
                }
                let v = json!(items);
                self.refs[id] = v.clone();
                v
            }
            b'y' | b'x' => {
                let v = json!(tag == b'y');
                self.refs.push(v.clone());
                v
            }
            b'n' => {
                let b: [u8; 8] = self.take(8)?.try_into().ok()?;
                let v = json!(f64::from_le_bytes(b));
                self.refs.push(v.clone());
                v
            }
            b's' => {
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let v = self.value(depth + 1)?;
                self.refs[id] = v.clone();
                v
            }
            b'R' => {
                let source = self.value(depth + 1)?;
                let flags = self.varint()?;
                let v = json!({"source":source,"flags":flags});
                self.refs.push(v.clone());
                v
            }
            b'Z' | b'z' => {
                let bits = self.varint()?;
                let len = usize::try_from(bits >> 1).ok()?;
                let bytes = self.take(len)?;
                // BigInt no interviene en los campos consumidos por el collector.
                let v = json!({"bigint":hex::encode(bytes),"negative":bits&1!=0});
                if tag == b'z' {
                    self.refs.push(v.clone());
                }
                v
            }
            b'B' | b'~' | b'\\' => {
                if tag == b'\\' {
                    self.varint()?;
                }
                let len = usize::try_from(self.varint()?).ok()?;
                if tag == b'~' {
                    self.varint()?;
                }
                let v = json!(self.take(len)?);
                self.refs.push(v.clone());
                v
            }
            b'r' => {
                let id = self.refs.len();
                self.refs.push(Value::Null);
                let mut props = serde_json::Map::new();
                loop {
                    match self.byte()? {
                        b'.' => break,
                        b'm' => {
                            props.insert("message".into(), self.value(depth + 1)?);
                        }
                        b's' => {
                            props.insert("stack".into(), self.value(depth + 1)?);
                        }
                        b'c' => {
                            props.insert("cause".into(), self.value(depth + 1)?);
                        }
                        b'E' | b'R' | b'F' | b'S' | b'T' | b'U' => {}
                        _ => return None,
                    }
                }
                let v = Value::Object(props);
                self.refs[id] = v.clone();
                v
            }
            b'?' => {
                self.varint()?;
                self.value(depth + 1)?
            }
            _ => return None,
        })
    }
}
pub(super) fn decode(bytes: &[u8]) -> Option<Value> {
    Decoder {
        bytes,
        pos: 0,
        refs: vec![],
    }
    .value(0)
}

pub(super) fn wal(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut records = vec![];
    let mut current = vec![];
    for block in bytes.chunks(32768) {
        let mut pos = 0;
        while pos + 7 <= block.len() {
            let len = u16::from_le_bytes([block[pos + 4], block[pos + 5]]) as usize;
            let kind = block[pos + 6];
            if !(1..=4).contains(&kind) || pos + 7 + len > block.len() {
                break;
            }
            let chunk = &block[pos + 7..pos + 7 + len];
            match kind {
                1 => {
                    records.push(chunk.to_vec());
                    current.clear();
                }
                2 => {
                    current = vec![chunk.to_vec()];
                }
                3 if !current.is_empty() => current.push(chunk.to_vec()),
                4 if !current.is_empty() => {
                    current.push(chunk.to_vec());
                    records.push(current.concat());
                    current.clear();
                }
                _ => {}
            }
            pos += 7 + len;
        }
    }
    records
}

pub(super) fn snappy(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut p = 0;
    let mut size = 0usize;
    let mut shift = 0;
    loop {
        let b = *bytes.get(p).ok_or("Snappy truncado")?;
        p += 1;
        size += (b as usize & 127) << shift;
        if size > 64 * 1024 * 1024 {
            return Err("Snappy excede 64 MB");
        }
        if b & 128 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return Err("Cabecera Snappy invalida");
        }
    }
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let tag = *bytes.get(p).ok_or("Snappy truncado")?;
        p += 1;
        let kind = tag & 3;
        if kind == 0 {
            let mut len = (tag >> 2) as usize + 1;
            if len > 60 {
                let extra = len - 60;
                let b = bytes.get(p..p + extra).ok_or("Snappy truncado")?;
                len = 1;
                for (i, b) in b.iter().enumerate() {
                    len += (*b as usize) << (8 * i);
                }
                p += extra;
            }
            let b = bytes.get(p..p + len).ok_or("Snappy truncado")?;
            if out.len() + len > size {
                return Err("Literal Snappy invalido");
            }
            out.extend_from_slice(b);
            p += len;
        } else {
            let extra = match kind {
                1 => 1,
                2 => 2,
                _ => 4,
            };
            let b = bytes.get(p..p + extra).ok_or("Snappy truncado")?;
            p += extra;
            let (len, offset) = if kind == 1 {
                (
                    (((tag >> 2) & 7) + 4) as usize,
                    ((tag as usize & 0xe0) << 3) | b[0] as usize,
                )
            } else {
                let mut offset = 0;
                for (i, b) in b.iter().enumerate() {
                    offset |= (*b as usize) << (8 * i);
                }
                ((tag >> 2) as usize + 1, offset)
            };
            if offset == 0 || offset > out.len() || out.len() + len > size {
                return Err("Copia Snappy invalida");
            }
            for _ in 0..len {
                out.push(out[out.len() - offset]);
            }
        }
    }
    Ok(out)
}
