use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{ArgGroup, Parser};
use vanavro::{GeneratorError, VanAvro};

/// Generate idiomatic Rust types from Apache Avro schemas.
#[derive(Debug, Parser)]
#[command(name = "vanavro", version, about, long_about = None)]
#[command(group(ArgGroup::new("input").required(true).args(["schemas", "idl"])))]
struct Cli {
    /// Input Avro schema files (`.avsc` JSON). Mutually exclusive with `--idl`.
    #[arg(long, num_args = 1.., value_name = "FILE", group = "input")]
    schemas: Vec<PathBuf>,

    /// Input Avro IDL file (`.avdl`). Mutually exclusive with `--schemas`.
    #[arg(long, value_name = "FILE", group = "input")]
    idl: Option<PathBuf>,

    /// Output file path. Defaults to stdout when omitted.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,

    /// Split `--output` into one file per namespace module, under a directory
    /// named after the output's file stem.
    #[arg(long, requires = "output")]
    split: bool,

    /// Derive `bon::Builder` on generated record structs.
    #[arg(long)]
    builder: bool,

    /// Disable the default `#[non_exhaustive]` attribute on generated enums.
    #[arg(long = "no-non-exhaustive")]
    no_non_exhaustive: bool,

    /// Disable the default collapse of a single-field enum-generating-union
    /// record into a bare enum; keep it as a struct with a `{Record}Union` enum.
    #[arg(long = "no-collapse-single-union")]
    no_collapse_single_union: bool,

    /// Tolerate a `logicalType` that matches no standard logical type and no
    /// registered custom mapping: ignore the annotation and lower the field to
    /// its base type instead of erroring.
    #[arg(long = "allow-unregistered-logical-types")]
    allow_unregistered_logical_types: bool,

    /// File whose contents are emitted at the top of every generated file
    /// (e.g. a license notice). Must contain only plain `//` or `/* */`
    /// comments (no doc comments).
    #[arg(long, value_name = "FILE")]
    header_file: Option<PathBuf>,
}

/// Read the `--header-file`, naming it in the error, since `GeneratorError::Io`
/// carries no path.
fn read_header(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("failed to read header file {}: {e}", path.display()),
        )
    })
}

fn main() -> miette::Result<()> {
    let cli = Cli::parse();
    run(cli, &mut std::io::stdout().lock()).map_err(miette::Report::new)
}

/// Run the generator as configured by `cli`, writing to `stdout` when no
/// `--output` is given.
fn run(cli: Cli, stdout: &mut impl Write) -> Result<(), GeneratorError> {
    // Set every typestate-tracked setter exactly once so the typestate is
    // fixed before we enter the accumulator loop. `maybe_idl_path` is the
    // bon-generated `Option`-flavoured setter — it lets us pass `cli.idl`
    // (which may be `None`) without conditionally changing the builder type.
    let mut builder = VanAvro::builder()
        .builder(cli.builder)
        .non_exhaustive(!cli.no_non_exhaustive)
        .collapse_single_union(!cli.no_collapse_single_union)
        .allow_unregistered_logical_types(cli.allow_unregistered_logical_types)
        .maybe_idl_path(cli.idl)
        .maybe_header(cli.header_file.as_deref().map(read_header).transpose()?);
    // SPEC §2.1: the library only sees the header text, so name the file in
    // an `InvalidHeader` error here.
    let name_header_file = |err| match (err, &cli.header_file) {
        (GeneratorError::InvalidHeader { detail }, Some(path)) => GeneratorError::InvalidHeader {
            detail: format!("{}: {detail}", path.display()),
        },
        (err, _) => err,
    };

    for path in &cli.schemas {
        let json = std::fs::read_to_string(path)?;
        builder = builder.schema_json(json);
    }

    match &cli.output {
        Some(path) if cli.split => builder.generate_to_tree(path),
        Some(path) => builder.generate_to_path(path),
        None => builder.generate_to_writer(stdout),
    }
    .map_err(name_header_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str =
        r#"{"type":"record","name":"R","namespace":"t","fields":[{"name":"x","type":"int"}]}"#;

    /// Run the CLI on a one-record schema in `dir` with the `extra`
    /// arguments, returning the result and what was written to stdout.
    fn run_with(dir: &Path, extra: &[&str]) -> (Result<(), GeneratorError>, String) {
        let schema = dir.join("r.avsc");
        std::fs::write(&schema, SCHEMA).expect("write schema");
        let mut args = vec!["vanavro", "--schemas", schema.to_str().unwrap()];
        args.extend_from_slice(extra);
        let mut stdout = Vec::new();
        let result = run(
            Cli::try_parse_from(args).expect("valid arguments"),
            &mut stdout,
        );
        (result, String::from_utf8(stdout).expect("UTF-8 output"))
    }

    /// Write `contents` to `header.txt` in `dir` and return its path.
    fn header_file(dir: &Path, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = dir.join("header.txt");
        std::fs::write(&path, contents).expect("write header");
        path
    }

    const HEADER: &str = "// SPDX-License-Identifier: MIT\n";

    // SPEC §2.1 / §11.6 — `--header-file` prepends the file's comments.
    #[test]
    fn header_file_is_prepended() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = header_file(tmp.path(), HEADER);
        let output = tmp.path().join("out.rs");
        let (result, stdout) = run_with(
            tmp.path(),
            &[
                "-o",
                output.to_str().unwrap(),
                "--header-file",
                header.to_str().unwrap(),
            ],
        );
        result.expect("generation succeeds");
        assert_eq!(stdout, "");
        let src = std::fs::read_to_string(output).expect("read output");
        assert!(src.starts_with(&format!("{HEADER}\npub mod t {{")), "{src}");
    }

    // SPEC §2.1 / §11.6 — the header also precedes output written to stdout.
    #[test]
    fn header_file_is_prepended_to_stdout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = header_file(tmp.path(), HEADER);
        let (result, stdout) = run_with(tmp.path(), &["--header-file", header.to_str().unwrap()]);
        result.expect("generation succeeds");
        assert!(
            stdout.starts_with(&format!("{HEADER}\npub mod t {{")),
            "{stdout}"
        );
    }

    // SPEC §2.1 / §8.3 / §11.6 — with `--split`, every file carries the header.
    #[test]
    fn header_file_is_prepended_to_every_split_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = header_file(tmp.path(), HEADER);
        let output = tmp.path().join("out.rs");
        let (result, _) = run_with(
            tmp.path(),
            &[
                "-o",
                output.to_str().unwrap(),
                "--split",
                "--header-file",
                header.to_str().unwrap(),
            ],
        );
        result.expect("generation succeeds");
        for file in ["out.rs", "out/t.rs"] {
            let src = std::fs::read_to_string(tmp.path().join(file)).expect(file);
            assert!(src.starts_with(&format!("{HEADER}\n")), "{file}: {src}");
        }
    }

    // SPEC §2.1 / §8.1 — a missing header file is an `Io` error naming it.
    #[test]
    fn missing_header_file_names_the_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = tmp.path().join("no-such-header.txt");
        let output = tmp.path().join("out.rs");
        let (result, _) = run_with(
            tmp.path(),
            &[
                "-o",
                output.to_str().unwrap(),
                "--header-file",
                header.to_str().unwrap(),
            ],
        );
        let err = result.expect_err("missing header file fails");
        let GeneratorError::Io(io) = &err else {
            panic!("expected Io, got {err:?}");
        };
        assert_eq!(io.kind(), std::io::ErrorKind::NotFound);
        assert!(io.to_string().contains("no-such-header.txt"), "{io}");
        assert!(!output.exists());
    }

    // SPEC §2.1 / §8.1 — a header file that is not UTF-8 is an `Io` error
    // naming it.
    #[test]
    fn non_utf8_header_file_names_the_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = header_file(tmp.path(), b"// \xff\n");
        let (result, stdout) = run_with(tmp.path(), &["--header-file", header.to_str().unwrap()]);
        let err = result.expect_err("non-UTF-8 header file fails");
        let GeneratorError::Io(io) = &err else {
            panic!("expected Io, got {err:?}");
        };
        assert_eq!(io.kind(), std::io::ErrorKind::InvalidData);
        let message = io.to_string();
        assert!(
            message.starts_with("failed to read header file "),
            "{message}"
        );
        assert!(message.contains("header.txt"), "{message}");
        assert_eq!(stdout, "");
    }

    // SPEC §2.1 / §8.1 — an invalid header file is an `InvalidHeader` error
    // naming it, and nothing is written.
    #[test]
    fn invalid_header_file_names_the_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let header = header_file(tmp.path(), "// License\nCopyright Acme\n");
        let output = tmp.path().join("out.rs");
        for split in [false, true] {
            let mut args = vec![
                "-o",
                output.to_str().unwrap(),
                "--header-file",
                header.to_str().unwrap(),
            ];
            if split {
                args.push("--split");
            }
            let (result, _) = run_with(tmp.path(), &args);
            let err = result.expect_err("invalid header fails");
            let GeneratorError::InvalidHeader { detail } = &err else {
                panic!("expected InvalidHeader, got {err:?}");
            };
            assert_eq!(
                *detail,
                format!(
                    "{}: line 2 contains `Copyright Acme` outside a comment, but only plain \
                     `//` or `/* */` comments are allowed",
                    header.display()
                )
            );
            assert!(!output.exists(), "split: {split}");
            assert!(!tmp.path().join("out").exists(), "split: {split}");
        }
        let (result, stdout) = run_with(tmp.path(), &["--header-file", header.to_str().unwrap()]);
        assert!(matches!(
            result,
            Err(GeneratorError::InvalidHeader { detail }) if detail.starts_with(&*header.to_string_lossy())
        ));
        assert_eq!(stdout, "");
    }
}
