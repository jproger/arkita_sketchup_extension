use std::io;

// One quarter of currently available physical RAM leaves headroom for the
// active model, the operating system, and other running applications.
pub fn working_budget(available: usize) -> usize { available / 4 }
// A source corner expands into topology, triangles and texture coordinates.
// This conservative allocation allowance is not a document-format limit.
pub fn corner_capacity(available: usize) -> usize { working_budget(available) / 4096 }

#[derive(Clone, Copy)]
pub struct ImportBudget {
    pub working: usize,
    pub input: usize,
    pub view: usize,
    pub image: usize,
    pub expanded: usize,
    pub corners: usize,
}
impl ImportBudget {
    pub fn from_available(available: usize) -> Self {
        let working = working_budget(available);
        Self { working, input: working / 8, view: working / 4,
            image: working / 8, expanded: working / 2, corners: corner_capacity(available) }
    }
}

#[cfg(windows)]
pub fn available_physical() -> io::Result<usize> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX::default();
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 { return Err(io::Error::last_os_error()); }
    Ok(usize::try_from(status.ullAvailPhys).unwrap_or(usize::MAX))
}

#[cfg(not(windows))]
pub fn available_physical() -> io::Result<usize> {
    let data = std::fs::read_to_string("/proc/meminfo")?;
    let kib = data.lines().find_map(|line| line.strip_prefix("MemAvailable:")?
        .split_whitespace().next()?.parse::<usize>().ok())
        .ok_or_else(|| io::Error::other("available memory unknown"))?;
    kib.checked_mul(1024).ok_or_else(|| io::Error::other("memory size overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_follows_available_memory() {
        assert_eq!(working_budget(4 * 4096 * 20480), 4096 * 20480);
        assert_eq!(corner_capacity(4 * 4096 * 20480), 20480);
        assert_eq!(corner_capacity(4 * 4096 * 20480 / 2), 10240);
        assert_eq!(corner_capacity(0), 0);
        let budget = ImportBudget::from_available(8 * 1024 * 1024 * 1024);
        assert_eq!(budget.working, 2 * 1024 * 1024 * 1024);
        assert_eq!(budget.input, 256 * 1024 * 1024);
        assert_eq!(budget.view, 512 * 1024 * 1024);
        assert_eq!(budget.image, 256 * 1024 * 1024);
        assert_eq!(budget.expanded, 1024 * 1024 * 1024);
    }
}
