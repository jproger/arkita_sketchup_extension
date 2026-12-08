const MAX_ENTRIES: usize = 4096;
const MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const END_RECORD: usize = 22;
const DIRECTORY_ENTRY: usize = 46;

#[derive(Debug, PartialEq, Eq)]
pub enum ZipBudgetError {
    Invalid,
    TooLarge,
}

#[derive(Default)]
struct Budget {
    expanded: usize,
    compressed: usize,
}

impl Budget {
    fn add(&mut self, expanded: usize, compressed: usize, compressed_limit: usize) -> Result<(), ZipBudgetError> {
        use ZipBudgetError::TooLarge;

        self.expanded = self.expanded.checked_add(expanded).ok_or(TooLarge)?;
        self.compressed = self.compressed.checked_add(compressed).ok_or(TooLarge)?;
        if expanded > MAX_ENTRY_BYTES || self.expanded > MAX_EXPANDED_BYTES
            || self.compressed > compressed_limit
        {
            return Err(TooLarge);
        }
        Ok(())
    }
}

fn short(bytes: &[u8], offset: usize) -> usize {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap()) as usize
}

fn long(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

pub fn check(bytes: &[u8], compressed_limit: usize) -> Result<(), ZipBudgetError> {
    use ZipBudgetError::{Invalid, TooLarge};

    let end = bytes.len().checked_sub(END_RECORD).ok_or(Invalid)?;
    let start = end.saturating_sub(u16::MAX as usize);
    let mut directory = None;
    // SketchUp prefixes its ZIP32 archive with model header records. Infer the
    // archive base from the directory offsets and accept only an unambiguous end record.
    for offset in (start..=end).rev() {
        let record = &bytes[offset..offset + END_RECORD];
        if !record.starts_with(b"PK\x05\x06") || offset + END_RECORD + short(record, 20) != bytes.len() {
            continue;
        }
        let count = short(record, 10);
        let size = long(record, 12);
        let relative = long(record, 16);
        let Some(first) = offset.checked_sub(size) else { continue };
        let Some(base) = first.checked_sub(relative) else { continue };
        if !bytes[base..first].starts_with(b"PK\x03\x04") {
            continue;
        }
        if directory.is_some() || long(record, 4) != 0 || count != short(record, 8)
            || count == u16::MAX as usize || size == u32::MAX as usize || relative == u32::MAX as usize
        {
            return Err(Invalid);
        }
        directory = Some((count, &bytes[first..offset]));
    }
    let (count, mut entries) = directory.ok_or(Invalid)?;
    if count > MAX_ENTRIES {
        return Err(TooLarge);
    }
    let mut budget = Budget::default();
    for _ in 0..count {
        let entry = entries.get(..DIRECTORY_ENTRY).ok_or(Invalid)?;
        if !entry.starts_with(b"PK\x01\x02") || short(entry, 34) != 0 {
            return Err(Invalid);
        }
        let expanded = long(entry, 24);
        let compressed = long(entry, 20);
        if short(entry, 10) == 0 && expanded != compressed {
            return Err(Invalid);
        }
        budget.add(expanded, compressed, compressed_limit)?;
        let next = DIRECTORY_ENTRY + short(entry, 28) + short(entry, 30) + short(entry, 32);
        entries = entries.get(next..).ok_or(Invalid)?;
    }
    if !entries.is_empty() {
        return Err(Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_accumulates_entries_and_their_retained_compressed_data() {
        let import_limit = crate::IMPORT_FILE_LIMIT as usize;
        let clipboard_limit = crate::CLIPBOARD_FILE_LIMIT as usize;
        let mut budget = Budget::default();
        budget.add(MAX_ENTRY_BYTES, import_limit / 2, import_limit).unwrap();
        budget.add(MAX_ENTRY_BYTES, import_limit / 2, import_limit).unwrap();
        assert_eq!(budget.add(0, 1, import_limit), Err(ZipBudgetError::TooLarge));
        assert_eq!(budget.add(1, 0, import_limit), Err(ZipBudgetError::TooLarge));
        let mut budget = Budget::default();
        budget.add(clipboard_limit, clipboard_limit, clipboard_limit).unwrap();
        assert_eq!(budget.add(1, 1, clipboard_limit), Err(ZipBudgetError::TooLarge));
        assert_eq!(Budget::default().add(MAX_ENTRY_BYTES + 1, 0, import_limit), Err(ZipBudgetError::TooLarge));
    }
}
