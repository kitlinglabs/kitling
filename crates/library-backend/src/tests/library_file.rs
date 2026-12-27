//! The Library file is read with the pick archive's entry checks.

use super::*;
use crate::library_file::{export_library_file, import_library_file};
use flate2::{Compression, write::GzEncoder};
use std::io::Write as _;

enum Entry<'a> {
    File(&'a str, &'a [u8]),
    Symlink(&'a str, &'a str),
    RawName(&'a [u8], &'a [u8]),
}

fn library_file(entries: &[Entry<'_>]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        match entry {
            Entry::File(path, content) => {
                header.set_size(u64::try_from(content.len())?);
                builder.append_data(&mut header, format!("kitling-library/{path}"), *content)?;
            }
            Entry::Symlink(path, target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                builder.append_link(&mut header, format!("kitling-library/{path}"), target)?;
            }
            Entry::RawName(name, content) => {
                header.set_size(u64::try_from(content.len())?);
                let old = header.as_old_mut();
                old.name = [0; 100];
                old.name[..name.len()].copy_from_slice(name);
                header.set_cksum();
                builder.append(&header, *content)?;
            }
        }
    }
    let mut encoder = builder.into_inner()?;
    encoder.flush()?;
    Ok(encoder.finish()?)
}

fn exported_entries() -> Result<Vec<domain::upstream::UpstreamFile>, Box<dyn Error>> {
    let source = tempdir()?;
    storage::authoring::ResourceAuthoring::default()
        .create_resource(source.path(), skill_input("Moved", "# Moved\n"))?;
    let out = tempdir()?;
    let file = out.path().join("moved.kitling-library");
    export_library_file(source.path(), &file)?;
    Ok(harnesses::upstream_archive::read_library_archive(
        fs::File::open(&file)?,
    )?)
}

fn exported_state() -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(exported_entries()?
        .into_iter()
        .find(|entry| entry.path == "state.json")
        .ok_or("state.json")?
        .content)
}

fn assert_refused_with_nothing_written(bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    let folder = tempdir()?;
    let file = folder.path().join("unsafe.kitling-library");
    fs::write(&file, bytes)?;
    let library = tempdir()?;

    let refused = import_library_file(library.path(), &file);

    assert!(
        matches!(&refused, Err(SqliteLibraryBackendError::LibraryFile(reason))
            if reason == "This file is not a Kitling Library file, or it is damaged."),
        "{refused:?}"
    );
    assert_eq!(
        fs::read_dir(library.path())?.count(),
        0,
        "nothing was written"
    );
    Ok(())
}

#[test]
fn a_library_file_with_a_long_history_is_imported() -> Result<(), Box<dyn Error>> {
    let mut entries = exported_entries()?;
    let state = entries
        .iter_mut()
        .find(|entry| entry.path == "state.json")
        .ok_or("state.json")?;
    // Trailing blanks take the state past the limit on a Resource's own files, as the file
    // lists of thousands of versions do.
    state.content.resize(
        usize::try_from(harnesses::bundle_entries::MAX_BUNDLE_FILE_BYTES)? + 1,
        b' ',
    );
    let packed = entries
        .iter()
        .map(|entry| Entry::File(&entry.path, &entry.content))
        .collect::<Vec<_>>();
    let folder = tempdir()?;
    let file = folder.path().join("long.kitling-library");
    fs::write(&file, library_file(&packed)?)?;
    let library = tempdir()?;

    let imported = import_library_file(library.path(), &file)?;

    assert_eq!(imported.resources, 1);
    Ok(())
}

#[test]
fn a_library_file_with_a_dot_dot_entry_is_refused_with_nothing_written()
-> Result<(), Box<dyn Error>> {
    let state = exported_state()?;
    assert_refused_with_nothing_written(&library_file(&[
        Entry::File("state.json", &state),
        Entry::RawName(b"kitling-library/../escaped.txt", b"out"),
    ])?)
}

#[test]
fn a_library_file_with_an_absolute_entry_is_refused_with_nothing_written()
-> Result<(), Box<dyn Error>> {
    let state = exported_state()?;
    assert_refused_with_nothing_written(&library_file(&[
        Entry::File("state.json", &state),
        Entry::RawName(b"/kitling-library/escaped.txt", b"out"),
    ])?)
}

#[test]
fn a_library_file_with_a_symlink_is_refused_with_nothing_written() -> Result<(), Box<dyn Error>> {
    let state = exported_state()?;
    assert_refused_with_nothing_written(&library_file(&[
        Entry::File("state.json", &state),
        Entry::Symlink("resources/linked", "/Users/someone/.ssh"),
    ])?)
}

#[test]
fn a_file_that_is_not_a_library_file_is_refused_with_nothing_written() -> Result<(), Box<dyn Error>>
{
    assert_refused_with_nothing_written(b"not a tarball")
}

#[test]
fn a_library_file_is_not_saved_inside_the_library_folder() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    storage::authoring::ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Moved", "# Moved\n"))?;

    let refused = export_library_file(library.path(), &library.path().join("x.kitling-library"));

    assert!(
        matches!(&refused, Err(SqliteLibraryBackendError::LibraryFile(reason))
            if reason == "Save the Library file outside the Library's own folder."),
        "{refused:?}"
    );
    assert!(!library.path().join("x.kitling-library").exists());
    Ok(())
}
