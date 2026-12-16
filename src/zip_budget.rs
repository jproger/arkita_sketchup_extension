const MAX_ENTRIES: usize = 4096;
#[derive(Clone, Copy)]
struct Limits {
    compressed: usize,
    entry: usize,
    expanded: usize,
}

const CLIPBOARD: Limits = Limits {
    compressed: crate::CLIPBOARD_FILE_LIMIT as usize,
    entry: 64 * 1024 * 1024,
    expanded: 128 * 1024 * 1024,
};
const FILE: Limits = Limits {
    compressed: crate::IMPORT_FILE_LIMIT,
    entry: crate::IMPORT_FILE_LIMIT,
    expanded: 2 * crate::IMPORT_FILE_LIMIT,
};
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
    fn add(&mut self, expanded: usize, compressed: usize, limits: Limits) -> Result<(), ZipBudgetError> {
        use ZipBudgetError::TooLarge;

        self.expanded = self.expanded.checked_add(expanded).ok_or(TooLarge)?;
        self.compressed = self.compressed.checked_add(compressed).ok_or(TooLarge)?;
        if expanded > limits.entry || self.expanded > limits.expanded || self.compressed > limits.compressed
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

pub fn check(bytes: &[u8], file_import: bool) -> Result<(), ZipBudgetError> {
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
    let limits = if file_import { FILE } else { CLIPBOARD };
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
        budget.add(expanded, compressed, limits)?;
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
        let mut budget = Budget::default();
        budget.add(FILE.entry, FILE.compressed / 2, FILE).unwrap();
        budget.add(FILE.entry, FILE.compressed / 2, FILE).unwrap();
        assert_eq!(budget.add(0, 1, FILE), Err(ZipBudgetError::TooLarge));
        assert_eq!(budget.add(1, 0, FILE), Err(ZipBudgetError::TooLarge));
        assert_eq!(Budget::default().add(FILE.entry + 1, 0, FILE), Err(ZipBudgetError::TooLarge));
        let mut budget = Budget::default();
        budget.add(CLIPBOARD.entry, CLIPBOARD.compressed, CLIPBOARD).unwrap();
        assert_eq!(budget.add(1, 1, CLIPBOARD), Err(ZipBudgetError::TooLarge));
        assert_eq!(Budget::default().add(CLIPBOARD.entry + 1, 0, CLIPBOARD), Err(ZipBudgetError::TooLarge));
    }
}
