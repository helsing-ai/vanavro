# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-12-14

### Added

- `.header(text)` on the builder and `--header-file <FILE>` on the CLI: emit a
  block of plain `//` or `/* */` comments (no doc comments), such as a license
  notice, at the top of every generated file, including each module file of a
  split output. Invalid headers fail with an error naming the line.

### Changed

- **Breaking:** `GeneratorError` has a new variant, `InvalidHeader`, raised for an
  invalid custom file header. Exhaustive `match`es on `GeneratorError` must
  handle it.
- **Breaking:** Bump `apache-avro` to 0.23. Generated code for `decimal`
  schemas now requires `apache-avro` 0.23, so dependent crates must upgrade
  their `apache-avro` dependency. `GeneratorError` wraps the 0.23
  `apache_avro::Error`.
- A record-level custom `logicalType` is now preserved in the generated
  schema's `attributes`.

## [0.1.1] - 2026-11-02

### Added

- `generate_to_tree(path)` on the builder and on `VanAvro`: like
  `generate_to_path`, but writes one file per namespace module, mirroring the
  Rust module tree.
- The CLI accepts a new argument, `--split` (requires `--output`), to split the
  generated output.

## [0.1.0]

- Initial release
