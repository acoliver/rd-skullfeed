use crate::data::{Store, StoreError};
#[cfg(target_os = "android")]
use std::path::PathBuf;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

#[cfg(test)]
const SAMPLE_EDITION: &[u8] = include_bytes!("../../../dev-docs/sample-edition.md");
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct InboxReport {
    imported: usize,
    quarantined: usize,
    errors: Vec<String>,
}

#[cfg(test)]
fn import_pending(store: &mut Store, directory: &Path) -> InboxReport {
    import_pending_with_cancel(store, directory, || false)
}

fn import_pending_with_cancel(
    store: &mut Store,
    directory: &Path,
    cancelled: impl Fn() -> bool,
) -> InboxReport {
    let mut report = InboxReport::default();
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", directory.display()));
            return report;
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report
                    .errors
                    .push(format!("{}: {error}", directory.display()));
                continue;
            }
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(file_type)
                if file_type.is_file()
                    && path
                        .extension()
                        .is_some_and(|extension| extension == OsStr::new("md")) =>
            {
                files.push(path);
            }
            Ok(_) => {}
            Err(error) => report.errors.push(format!("{}: {error}", path.display())),
        }
    }
    files.sort();

    for path in files {
        if cancelled() {
            break;
        }
        import_file(store, directory, &path, &mut report);
    }
    report
}

fn import_file(store: &mut Store, directory: &Path, path: &Path, report: &mut InboxReport) {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            report.errors.push(format!("{}: {error}", path.display()));
            return;
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            report.errors.push(format!("{}: {error}", path.display()));
            return;
        }
    };
    if !metadata.is_file() {
        return;
    }
    if metadata.len() > MAX_FILE_BYTES {
        quarantine(path, directory, report);
        return;
    }

    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or_default());
    if let Err(error) = file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes) {
        report.errors.push(format!("{}: {error}", path.display()));
        return;
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        quarantine(path, directory, report);
        return;
    }

    match store.import(&bytes) {
        Ok(()) => {
            report.imported += 1;
            if let Err(error) = fs::remove_file(path) {
                report.errors.push(format!(
                    "{}: imported but could not remove private staging file: {error}",
                    path.display()
                ));
            }
        }
        Err(StoreError::InvalidEdition(_)) => quarantine(path, directory, report),
        Err(error) => report.errors.push(format!("{}: {error}", path.display())),
    }
}

fn quarantine(path: &Path, directory: &Path, report: &mut InboxReport) {
    match quarantine_file(path, directory) {
        Ok(()) => report.quarantined += 1,
        Err(error) => report.errors.push(format!("{}: {error}", path.display())),
    }
}

fn quarantine_file(path: &Path, directory: &Path) -> io::Result<()> {
    let quarantine = directory.join("quarantine");
    fs::create_dir_all(&quarantine)?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "inbox entry has no filename")
    })?;
    let mut destination = quarantine.join(name);
    let mut suffix = 1_u64;
    while destination.try_exists()? {
        destination = quarantine.join(format!("{}.{}", name.to_string_lossy(), suffix));
        suffix = suffix
            .checked_add(1)
            .ok_or_else(|| io::Error::other("quarantine filename suffix exhausted"))?;
    }
    fs::rename(path, destination)
}

#[cfg(target_os = "android")]
pub(super) struct InboxWorker {
    inbox_directory: PathBuf,
    database_path: PathBuf,
    queue: worldrunner::scene::viewer::WorkQueue<InboxReport>,
    active: bool,
    rescan_requested: bool,
    awaiting_foreground: bool,
}

#[cfg(target_os = "android")]
impl InboxWorker {
    pub(super) fn new(
        inbox_directory: PathBuf,
        database_path: PathBuf,
        queue: worldrunner::scene::viewer::WorkQueue<InboxReport>,
    ) -> Self {
        Self {
            inbox_directory,
            database_path,
            queue,
            active: false,
            rescan_requested: false,
            awaiting_foreground: false,
        }
    }

    pub(super) fn start_cold_launch(&mut self) {
        self.request_scan();
    }

    pub(super) fn backgrounded(&mut self) {
        self.awaiting_foreground = true;
    }

    pub(super) fn foregrounded(&mut self) {
        if std::mem::take(&mut self.awaiting_foreground) {
            self.request_scan();
        }
    }

    pub(super) fn work_ready(&mut self) -> bool {
        let mut completed = false;
        while let Some(completion) = self.queue.try_recv() {
            completed = true;
            self.active = false;
            match completion.result {
                Ok(report) => {
                    for error in report.errors {
                        eprintln!("skullfeed inbox: {error}");
                    }
                    if report.imported > 0 || report.quarantined > 0 {
                        eprintln!(
                            "skullfeed inbox: imported {}, quarantined {}",
                            report.imported, report.quarantined
                        );
                    }
                }
                Err(error) => eprintln!("skullfeed inbox worker: {error}"),
            }
        }
        if completed && std::mem::take(&mut self.rescan_requested) {
            self.submit_scan();
        }
        completed
    }

    fn request_scan(&mut self) {
        if self.active {
            self.rescan_requested = true;
        } else {
            self.submit_scan();
        }
    }

    fn submit_scan(&mut self) {
        let inbox_directory = self.inbox_directory.clone();
        let database_path = self.database_path.clone();
        match self.queue.submit(move |cancelled| {
            if cancelled.is_cancelled() {
                return InboxReport::default();
            }
            let mut store = match Store::open(&database_path) {
                Ok(store) => store,
                Err(error) => {
                    return InboxReport {
                        errors: vec![format!("{}: {error}", database_path.display())],
                        ..InboxReport::default()
                    };
                }
            };
            import_pending_with_cancel(&mut store, &inbox_directory, || cancelled.is_cancelled())
        }) {
            Ok(_) => self.active = true,
            Err(error) => eprintln!("skullfeed inbox worker: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{import_pending, SAMPLE_EDITION};
    use crate::data::Store;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("skullfeed-inbox-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test inbox");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn memory_store() -> Store {
        Store::open(Path::new(":memory:")).expect("open in-memory store")
    }

    #[test]
    fn duplicate_files_import_once_and_remove_private_staging_files() {
        let directory = TestDirectory::new();
        let first = directory.path().join("first.md");
        let duplicate = directory.path().join("second.md");
        fs::write(&first, SAMPLE_EDITION).expect("write first edition");
        fs::write(&duplicate, SAMPLE_EDITION).expect("write duplicate edition");
        let mut store = memory_store();

        let report = import_pending(&mut store, directory.path());

        assert_eq!(report.imported, 2);
        assert_eq!(report.quarantined, 0);
        assert_eq!(report.errors, Vec::<String>::new());
        assert!(!first.exists());
        assert!(!duplicate.exists());
        assert_eq!(
            store.revision_count("sample:15").expect("revision count"),
            1
        );
    }

    #[test]
    fn malformed_file_is_quarantined_without_changing_committed_store_data() {
        let directory = TestDirectory::new();
        let malformed = String::from_utf8_lossy(SAMPLE_EDITION).replace("## 1. ", "## 2. ");
        fs::write(directory.path().join("malformed.md"), malformed.as_bytes())
            .expect("write malformed edition");
        let mut store = memory_store();
        store.import(SAMPLE_EDITION).expect("seed existing edition");

        let report = import_pending(&mut store, directory.path());

        assert_eq!(report.imported, 0);
        assert_eq!(report.quarantined, 1);
        assert_eq!(
            store.export().expect("export committed edition"),
            SAMPLE_EDITION
        );
        assert_eq!(
            store.revision_count("sample:15").expect("revision count"),
            1
        );
        assert!(directory.path().join("quarantine/malformed.md").is_file());
        assert!(!directory.path().join("malformed.md").exists());
    }

    #[test]
    fn imported_file_exports_as_its_exact_original_bytes() {
        let directory = TestDirectory::new();
        fs::write(directory.path().join("raw.md"), SAMPLE_EDITION).expect("write edition");
        let mut store = memory_store();

        let report = import_pending(&mut store, directory.path());

        assert_eq!(report.imported, 1);
        assert_eq!(store.export().expect("export edition"), SAMPLE_EDITION);
    }
}
