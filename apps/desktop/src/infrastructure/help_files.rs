//! The production Help port (`desktop_app::help::HelpFiles`): the log files, the Downloads
//! folder Save logs writes to, and this Mac's version.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use desktop_app::help::{HelpFiles, SAVED_LOG_DAYS, redact, session_lines};

use super::logging::{FILE_COUNT, log_directory, log_file_name};

/// Where the logs, Downloads and home are.
pub(crate) struct LogFolder {
    logs: Option<PathBuf>,
    downloads: Option<PathBuf>,
    home: Option<PathBuf>,
    /// Whether Show in Finder reaches Finder; the sandbox's only logs it.
    finder: bool,
}

impl LogFolder {
    /// This process's: the logs where they are written (`KITLING_LOG_DIR`, else
    /// `~/Library/Logs/Kitling`) and `~/Downloads`.
    pub(crate) fn machine() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self {
            logs: log_directory(),
            downloads: home.as_ref().map(|home| home.join("Downloads")),
            home,
            finder: true,
        }
    }

    /// Only what is under `home`, whatever `KITLING_LOG_DIR` says: the verify sandbox's.
    #[cfg_attr(not(any(test, feature = "verify")), allow(dead_code))]
    pub(crate) fn under(home: &Path) -> Self {
        Self {
            logs: Some(home.join("Library/Logs/Kitling")),
            downloads: Some(home.join("Downloads")),
            home: Some(home.to_path_buf()),
            finder: false,
        }
    }

    /// The log files there are, oldest first.
    fn files(&self) -> Vec<PathBuf> {
        let Some(logs) = &self.logs else {
            return Vec::new();
        };
        (0..FILE_COUNT)
            .rev()
            .map(|index| logs.join(log_file_name(index)))
            .filter(|path| path.is_file())
            .collect()
    }

    fn save(&self, today: chrono::NaiveDate, now: SystemTime) -> Result<PathBuf, String> {
        let since = now
            .checked_sub(Duration::from_secs(
                u64::from(SAVED_LOG_DAYS) * 24 * 60 * 60,
            ))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let recent = self
            .files()
            .into_iter()
            .filter(|path| {
                fs::metadata(path)
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified >= since)
            })
            .collect::<Vec<_>>();
        if recent.is_empty() {
            return Err(format!(
                "Kitling has no logs from the last {SAVED_LOG_DAYS} days."
            ));
        }
        let Some(downloads) = &self.downloads else {
            return Err("Kitling couldn’t find your Downloads folder.".to_owned());
        };
        let name = format!("Kitling-logs-{}", today.format("%Y-%m-%d"));
        let destination = downloads.join(format!("{name}.zip"));
        let partial = downloads.join(format!(".{name}.zip.partial"));
        let written = fs::create_dir_all(downloads)
            .and_then(|()| self.write_zip(&name, &recent, &partial))
            .and_then(|()| fs::rename(&partial, &destination));
        written.map(|()| destination).map_err(|error| {
            let _ = fs::remove_file(&partial);
            tracing::warn!(%error, "saving the logs failed");
            format!("Kitling couldn’t save the logs: {error}.")
        })
    }

    /// Writes `files`, each line redacted, into a zip at `path` under the folder `name`.
    fn write_zip(&self, name: &str, files: &[PathBuf], path: &Path) -> io::Result<()> {
        use zip::{CompressionMethod, write::SimpleFileOptions};
        let file = fs::File::create(path)?;
        let mut archive = zip::ZipWriter::new(io::BufWriter::new(file));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o600);
        for source in files {
            let Some(file_name) = source.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let text = fs::read(source)?;
            archive.start_file(format!("{name}/{file_name}"), options)?;
            for line in String::from_utf8_lossy(&text).lines() {
                archive.write_all(redact(line, self.home.as_deref()).as_bytes())?;
                archive.write_all(b"\n")?;
            }
        }
        archive
            .finish()?
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_all()
    }
}

impl HelpFiles for LogFolder {
    fn log_lines(&self, session: Option<&str>, limit: usize) -> Vec<String> {
        let mut lines = Vec::new();
        for path in self.files() {
            match fs::read(&path) {
                Ok(text) => lines.extend(String::from_utf8_lossy(&text).lines().map(str::to_owned)),
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "a log file couldn't be read");
                }
            }
        }
        let lines = session.map_or_else(|| &lines[..], |session| session_lines(&lines, session));
        lines[lines.len().saturating_sub(limit)..].to_vec()
    }

    fn save_logs(&self, today: chrono::NaiveDate) -> Result<PathBuf, String> {
        self.save(today, SystemTime::now())
    }

    fn system_version(&self) -> Option<String> {
        let plist = fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
        product_version(&plist)
    }

    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn show_in_finder(&self, path: &Path) {
        if !self.finder {
            tracing::info!("verify sandbox: not showing a file in Finder");
            return;
        }
        if let Err(error) = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
        {
            tracing::warn!(%error, "Finder couldn't show the saved logs");
        }
    }
}

/// `ProductVersion` from `SystemVersion.plist`'s XML.
fn product_version(plist: &str) -> Option<String> {
    let after_key = &plist[plist.find("<key>ProductVersion</key>")?..];
    let start = after_key.find("<string>")? + "<string>".len();
    let end = after_key[start..].find("</string>")?;
    Some(after_key[start..start + end].trim().to_owned()).filter(|version| !version.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn date() -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap_or_else(|| panic!("a date"))
    }

    /// Save logs zips the files written in the last three days, each line with home as `~` and
    /// tokens removed, as `Kitling-logs-<date>.zip` in Downloads; an older file stays out.
    #[test]
    fn saved_logs_are_recent_redacted_and_in_downloads() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let folder = LogFolder::under(home.path());
        let logs = home.path().join("Library/Logs/Kitling");
        fs::create_dir_all(&logs)?;
        let home_text = home.path().display().to_string();
        fs::write(
            logs.join("kitling.log"),
            format!("read {home_text}/.codex\nAuthorization: Bearer s3cret\n"),
        )?;
        let old = logs.join("kitling.log.3");
        fs::write(&old, "old line\n")?;
        fs::File::options()
            .write(true)
            .open(&old)?
            .set_modified(SystemTime::now() - Duration::from_hours(5 * 24))?;

        let saved = folder.save(date(), SystemTime::now())?;

        assert_eq!(
            saved,
            home.path().join("Downloads/Kitling-logs-2026-11-30.zip")
        );
        let mut archive = zip::ZipArchive::new(fs::File::open(&saved)?)?;
        assert_eq!(archive.len(), 1, "the old file stays out");
        let mut text = String::new();
        archive
            .by_name("Kitling-logs-2026-11-30/kitling.log")?
            .read_to_string(&mut text)?;
        assert_eq!(text, "read ~/.codex\nAuthorization: ***\n");
        assert!(
            !home
                .path()
                .join("Downloads/.Kitling-logs-2026-11-30.zip.partial")
                .exists(),
            "no partial file is left"
        );
        Ok(())
    }

    /// With no recent logs nothing is written, and the person is told why.
    #[test]
    fn no_recent_logs_saves_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let saved = LogFolder::under(home.path()).save(date(), SystemTime::now());
        assert_eq!(
            saved,
            Err("Kitling has no logs from the last 3 days.".to_owned())
        );
        assert!(!home.path().join("Downloads").exists());
        Ok(())
    }

    /// The last lines read across the rotated files, oldest first; a session's lines are only
    /// what it wrote.
    #[test]
    fn log_lines_run_across_files_and_sessions() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let logs = home.path().join("Library/Logs/Kitling");
        fs::create_dir_all(&logs)?;
        let start = |id: &str| {
            format!(
                r#"{{"fields":{{"message":"{}","session_id":"{id}"}}}}"#,
                desktop_app::help::SESSION_START_MESSAGE
            )
        };
        fs::write(logs.join("kitling.log.1"), format!("{}\na1\n", start("a")))?;
        fs::write(
            logs.join("kitling.log"),
            format!("a2\n{}\nb1\n", start("b")),
        )?;
        let folder = LogFolder::under(home.path());

        assert_eq!(
            folder.log_lines(None, 3),
            vec!["a2".to_owned(), start("b"), "b1".to_owned()]
        );
        assert_eq!(
            folder.log_lines(Some("a"), 200),
            vec![start("a"), "a1".to_owned(), "a2".to_owned()]
        );
        assert_eq!(folder.log_lines(Some("a"), 1), vec!["a2".to_owned()]);
        Ok(())
    }

    #[test]
    fn the_macos_version_is_read_from_the_system_plist() {
        let plist = "<dict>\n<key>ProductName</key>\n<string>macOS</string>\n<key>ProductVersion</key>\n<string>26.1</string>\n</dict>";
        assert_eq!(product_version(plist).as_deref(), Some("26.1"));
        assert_eq!(product_version("<dict></dict>"), None);
    }
}
