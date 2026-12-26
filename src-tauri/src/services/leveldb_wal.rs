pub fn unpack_level_db_wal(bytes: &[u8]) -> Vec<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;
    fn record(kind: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 7];
        out[4..6].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
        out[6] = kind;
        out.extend(bytes);
        out
    }
    #[test]
    fn binary_blocks_fragments_empty_chunks_and_invalid_tails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("000001.log");
        let mut bytes = record(2, &vec![b'a'; 32761]);
        bytes.extend(record(3, b"middle"));
        bytes.extend(record(4, b"end"));
        bytes.extend(record(1, b"full"));
        bytes.extend(record(1, b""));
        bytes.extend([0, 0, 0, 0, 20, 0, 1, b'x']);
        std::fs::write(&path, &bytes).unwrap();
        let records = unpack_level_db_wal(&std::fs::read(path).unwrap());
        assert_eq!(records.len(), 3);
        assert_eq!(&records[0][32761..], b"middleend");
        assert_eq!(records[1], b"full");
        assert!(records[2].is_empty());
        for kind in [0, 3, 4, 5, 255] {
            assert!(unpack_level_db_wal(&record(kind, b"orphan")).is_empty());
        }
        let mut bytes = record(2, b"old");
        bytes.extend(record(2, b"new"));
        bytes.extend(record(4, b"end"));
        assert_eq!(unpack_level_db_wal(&bytes), vec![b"newend".to_vec()]);
        let mut bytes = record(2, b"");
        bytes.extend(record(4, b"end"));
        assert_eq!(unpack_level_db_wal(&bytes), vec![b"end".to_vec()]);
        let mut bytes = vec![0; 32768];
        bytes.extend(record(1, b"next"));
        assert_eq!(unpack_level_db_wal(&bytes), vec![b"next".to_vec()]);
        for len in 0..7 {
            assert!(unpack_level_db_wal(&vec![0; len]).is_empty());
        }
    }
}
