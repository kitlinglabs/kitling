# Release fixture Libraries

One Library database for each published release, named after it (`v0.2.0.db`). The storage test
`every_release_fixture_opens_with_its_contents_and_the_current_schema`
(`src/library_store/tests/migrations.rs`) opens each with the current build and checks that its
Resources and Revisions survive and that it ends with the same schema as a new Library.

To add one, run the released build, add a few skills (one with more than one version), a
Project and a followed source, quit Kitling, and copy the database as one file:

```sh
sqlite3 "$HOME/Library/Application Support/Kitling/Library/workspace.db" \
  "VACUUM INTO 'crates/storage/tests/fixtures/libraries/v<version>.db'"
```

`VACUUM INTO` writes a single file with the write-ahead log folded in. Never edit a fixture
after it is added; a schema change that breaks one needs a migration step, not a new fixture.
