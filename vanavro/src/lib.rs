//! `vanavro` — generate idiomatic Rust types from Apache Avro schemas.
//!
//! Public API surface:
//!
//! - [`VanAvro`] — the configured generator. Construct via [`VanAvro::builder`].
//! - [`VanAvroBuilder`] — `bon`-derived fluent builder.
//! - [`GeneratorError`] — single error type returned from every generation
//!   call, suitable for `miette` rendering.

use std::io::Write;
use std::path::{Path, PathBuf};

use bon::Builder;
use miette::Diagnostic;
use thiserror::Error;

mod codegen;
mod logical;
mod schema;
mod split;

pub use logical::AvroType;

/// A custom Avro `logicalType` mapping, built fluently and handed to
/// [`VanAvroBuilder::with_logical_type`].
///
/// Construct via the `bon`-generated builder: the three positional arguments to
/// [`CustomLogicalType::builder`] are the `logicalType` name, the Avro shape it
/// decorates, and the Rust type emitted for fields carrying it. The optional
/// `converter`, `builder_with`, and `force_eq_hash` setters cover the
/// `serde_with` adapter, the `bon` `#[builder(with = …)]` text,
/// and the `Eq + Hash` uplift override respectively.
///
/// ```
/// use vanavro::{AvroType, CustomLogicalType};
///
/// // Plain mapping (round-trips under `apache-avro` on its own):
/// let _url = CustomLogicalType::builder("url", AvroType::String, "::url::Url").build();
///
/// // Converter-backed, and forced `Eq + Hash` so it doesn't block the uplift:
/// let _wgs84 = CustomLogicalType::builder("wgs84", AvroType::Bytes, "::geo::Wgs84")
///     .converter("crate::serde_wgs84::Wgs84")
///     .force_eq_hash(true)
///     .build();
/// ```
#[derive(Debug, Clone, Builder)]
pub struct CustomLogicalType {
    /// The `logicalType` string this mapping is keyed on.
    #[builder(start_fn, into)]
    name: String,
    /// The Avro shape the annotation decorates.
    #[builder(start_fn)]
    avro_type: AvroType,
    /// Rust type path emitted verbatim for fields carrying this `logicalType`.
    #[builder(start_fn, into)]
    rust_type: String,
    /// Optional `serde_with` converter routing (de)serialisation.
    #[builder(into)]
    converter: Option<String>,
    /// Optional `bon` `#[builder(with = …)]` text, emitted verbatim on every
    /// field resolving to this mapping when generation runs with `--builder`,
    /// except multi-variant union arms. Lets callers
    /// attach a conversion closure / function path for validation and
    /// ergonomic construction. It never affects serde,
    /// derives, or the wire schema, and is a silent no-op without `--builder`.
    #[builder(into)]
    builder_with: Option<String>,
    /// Force the owning record's `Eq + Hash` uplift to treat this field as
    /// `Eq + Hash`, even though `rust_type` is opaque to vanavro.
    /// Defaults to `false` (conservative); set `true` only when `rust_type`
    /// genuinely implements both. Setting this on a mapping used in a map-value
    /// position is a contradiction (the field is a `HashMap`, never `Hash`) and
    /// fails generation with [`GeneratorError::ForceEqHashOnMap`].
    #[builder(default)]
    force_eq_hash: bool,
}

/// Configured generator. Instantiate with [`VanAvro::builder`].
///
/// ```
/// use vanavro::VanAvro;
///
/// let _cfg = VanAvro::builder()
///     .schema_json("{}")
///     .build();
/// ```
#[derive(Debug, Clone, Builder)]
pub struct VanAvro {
    /// Accumulated `.avsc` JSON inputs. Populated via the
    /// [`VanAvroBuilder::schema_json`] extension setter.
    #[builder(field)]
    schema_jsons: Vec<String>,

    /// Caller-registered custom logical types. Populated via the
    /// [`VanAvroBuilder::with_logical_type`] extension setter.
    #[builder(field)]
    logical_types: logical::LogicalTypeRegistry,

    /// Path to an optional `.avdl` IDL input.
    #[builder(into)]
    idl_path: Option<PathBuf>,

    /// Whether to derive `bon::Builder` on generated record structs. Read by
    /// the codegen pipeline via `codegen_options`.
    #[builder(default)]
    builder: bool,

    /// Whether to emit `#[non_exhaustive]` on generated enums. Defaults to
    /// `true`. Read by the codegen pipeline via `codegen_options`.
    #[builder(default = true)]
    non_exhaustive: bool,

    /// Whether to collapse a single-field enum-generating-union record into a
    /// bare public enum. Defaults to `true`; set `false` to keep
    /// such records as ordinary structs with a sibling `{Record}Union` enum.
    /// Read by the codegen pipeline via `codegen_options`.
    #[builder(default = true)]
    collapse_single_union: bool,

    /// Whether to tolerate a `logicalType` that matches no standard logical type
    /// and no registered custom mapping. Defaults to `false`, which
    /// raises [`GeneratorError::UnknownLogicalType`] so typos are caught. When
    /// `true`, such an annotation is ignored and the field lowers to its base
    /// type, exactly as `apache-avro` does when it drops the annotation. Read by
    /// the codegen pipeline via `codegen_options`.
    #[builder(default)]
    allow_unregistered_logical_types: bool,

    /// Text emitted at the top of every generated file, e.g. a license
    /// notice. Must consist solely of plain `//` or `/* */` comments (no doc
    /// comments) and whitespace; anything else fails generation with
    /// [`GeneratorError::InvalidHeader`]. A leading byte-order mark and
    /// trailing whitespace are removed, and a blank line separates the header
    /// from the generated items. A header that is empty or all whitespace is
    /// treated as no header.
    #[builder(into)]
    header: Option<String>,
}

impl<S: van_avro_builder::State> VanAvroBuilder<S> {
    /// Append an `.avsc` JSON schema. Can be called repeatedly.
    pub fn schema_json(mut self, schema: impl Into<String>) -> Self {
        self.schema_jsons.push(schema.into());
        self
    }

    /// Register a custom Avro `logicalType` mapping, built fluently
    /// via [`CustomLogicalType`].
    ///
    /// Registering the same `logicalType` name twice replaces the earlier entry
    /// (last-write-wins).
    ///
    /// ```
    /// use vanavro::{AvroType, CustomLogicalType, VanAvro};
    ///
    /// let _cfg = VanAvro::builder().with_logical_type(
    ///     CustomLogicalType::builder("url", AvroType::String, "::url::Url").build(),
    /// );
    /// ```
    pub fn with_logical_type(mut self, logical_type: CustomLogicalType) -> Self {
        self.logical_types.insert(
            logical_type.name,
            logical_type.avro_type,
            logical_type.rust_type,
            logical_type.converter,
            logical_type.builder_with,
            logical_type.force_eq_hash,
        );
        self
    }
}

impl<S: van_avro_builder::IsComplete> VanAvroBuilder<S> {
    /// Run the generator and return the formatted Rust source.
    pub fn generate(self) -> Result<String, GeneratorError> {
        self.build().generate()
    }

    /// Run the generator and stream output into `writer`.
    pub fn generate_to_writer<W: Write>(self, writer: &mut W) -> Result<(), GeneratorError> {
        self.build().generate_to_writer(writer)
    }

    /// Run the generator and atomically write output to `path`.
    pub fn generate_to_path(self, path: impl AsRef<Path>) -> Result<(), GeneratorError> {
        self.build().generate_to_path(path)
    }

    /// Run the generator and atomically write output to `path`, split into one
    /// file per namespace module. See [`VanAvro::generate_to_tree`].
    pub fn generate_to_tree(self, path: impl AsRef<Path>) -> Result<(), GeneratorError> {
        self.build().generate_to_tree(path)
    }
}

impl VanAvro {
    /// Run the generator and return the formatted Rust source.
    pub fn generate(&self) -> Result<String, GeneratorError> {
        let header = self.validated_header()?;
        Ok(render(&self.generate_file()?, header))
    }

    /// Run the generator and stream output into `writer`.
    pub fn generate_to_writer<W: Write>(&self, writer: &mut W) -> Result<(), GeneratorError> {
        let source = self.generate()?;
        writer.write_all(source.as_bytes())?;
        Ok(())
    }

    /// Run the generator and atomically write output to `path`, through a
    /// sibling temp file renamed on success. Nothing is written if generation
    /// fails.
    pub fn generate_to_path(&self, path: impl AsRef<Path>) -> Result<(), GeneratorError> {
        let path = path.as_ref();
        let header = self.validated_header()?;
        let file = self.generate_file()?;
        write_atomically(output_parent(path), path, &render(&file, header))
    }

    /// Run the generator and atomically write output to `path`, split into one
    /// file per namespace module.
    ///
    /// `path` holds the root module, and each namespace module is written to
    /// its own file under a directory named after `path`'s stem:
    /// `out/gen.rs` declares `#[path = "gen/com.rs"] pub mod com;`,
    /// `out/gen/com.rs` declares `#[path = "com/example.rs"] pub mod example;`,
    /// and so on. The explicit `#[path]` attributes keep the root file
    /// `include!`-able.
    ///
    /// Each file is written through a sibling temp file and renamed on
    /// success, and nothing is written at all if generation fails. Files left
    /// over from a previous run whose namespace no longer exists are not
    /// removed; they are unreferenced and do not affect compilation.
    ///
    /// `path` is expected to have a file extension (e.g. `.rs`) and a valid
    /// UTF-8 file stem. This is not checked: without an extension the module
    /// directory would be `path` itself, and a non-UTF-8 stem cannot be
    /// represented faithfully in the `#[path]` attributes.
    pub fn generate_to_tree(&self, path: impl AsRef<Path>) -> Result<(), GeneratorError> {
        let path = path.as_ref();
        let header = self.validated_header()?;
        let file = self.generate_file()?;
        let parent = output_parent(path);

        // SPEC §8.3: the path is assumed well-formed and is not validated.
        // Each module file is written atomically (SPEC §8.2).
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let (root, modules) = split::split(file, &stem);
        let module_dir = parent.join(&*stem);
        for (relative, module) in &modules {
            let target = module_dir.join(relative);
            let dir = target.parent().unwrap_or(&module_dir);
            std::fs::create_dir_all(dir)?;
            write_atomically(dir, &target, &render(module, header))?;
        }
        // The root goes last, so it never references a module file that has
        // not been written yet.
        write_atomically(parent, path, &render(&root, header))
    }

    fn generate_file(&self) -> Result<syn::File, GeneratorError> {
        let resolved = schema::parse(&self.schema_jsons, self.idl_path.as_deref())?;
        codegen::generate_file(
            &resolved.schemas,
            &resolved.raw_names,
            &self.logical_types,
            self.codegen_options(),
        )
    }

    /// The configured header without a leading byte-order mark and trailing
    /// whitespace, or `None` if there is no header or it is blank. Whitespace
    /// here is what rustc accepts, so other Unicode whitespace is an error
    /// rather than silently trimmed.
    ///
    /// Fails with [`GeneratorError::InvalidHeader`] if the header contains
    /// anything but whitespace and plain comments.
    fn validated_header(&self) -> Result<Option<&str>, GeneratorError> {
        let Some(header) = self.header.as_deref() else {
            return Ok(None);
        };
        // SPEC §11.6: a leading BOM is dropped, as rustc drops it from a source
        // file, so a header saved by an editor that writes one is accepted.
        let header = header
            .strip_prefix('\u{FEFF}')
            .unwrap_or(header)
            .trim_end_matches(is_rust_whitespace);
        if header.is_empty() {
            return Ok(None);
        }
        match scan_header(header) {
            None => Ok(Some(header)),
            Some((offset, problem)) => Err(GeneratorError::InvalidHeader {
                detail: problem.describe(header, offset),
            }),
        }
    }

    fn codegen_options(&self) -> codegen::CodegenOptions {
        codegen::CodegenOptions {
            builder: self.builder,
            non_exhaustive: self.non_exhaustive,
            collapse_single_union: self.collapse_single_union,
            allow_unregistered_logical_types: self.allow_unregistered_logical_types,
        }
    }
}

/// Why a file header is not made up solely of whitespace and plain comments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderProblem {
    /// A text direction codepoint, which rustc rejects even inside comments.
    TextDirection(char),
    /// A block comment without its closing `*/`.
    UnterminatedComment,
    /// A `///`, `//!`, `/** */` or `/*! */` comment.
    DocComment,
    /// Unicode whitespace outside a comment that rustc does not accept.
    Whitespace(char),
    /// Anything else outside a comment, i.e. code.
    Code,
}

impl HeaderProblem {
    /// An error detail for this problem found at byte `offset` of `header`.
    fn describe(self, header: &str, offset: usize) -> String {
        const ONLY_COMMENTS: &str = "only plain `//` or `/* */` comments are allowed";
        let line = header[..offset].matches('\n').count() + 1;
        match self {
            Self::TextDirection(c) => format!(
                "line {line} contains U+{:04X}, a text direction codepoint that rustc \
                 rejects even inside comments (lint `text_direction_codepoint_in_comment`)",
                c as u32
            ),
            Self::UnterminatedComment => {
                format!("the block comment starting on line {line} is never closed with `*/`")
            }
            Self::DocComment => format!(
                "line {line} contains a doc comment (`///`, `//!`, `/** */` or `/*! */`), \
                 but {ONLY_COMMENTS}"
            ),
            Self::Whitespace(c) => format!(
                "line {line} contains U+{:04X} outside a comment, which Rust does not \
                 accept as whitespace",
                c as u32
            ),
            Self::Code => {
                const MAX: usize = 40;
                let text = header[offset..].lines().next().unwrap_or_default();
                let snippet = match text.char_indices().nth(MAX) {
                    Some((end, _)) => format!("{}…", &text[..end]),
                    None => text.to_owned(),
                };
                // An invisible first character (a stray BOM, a zero-width
                // space, a control character) would leave the quote looking
                // harmless, so name it.
                let first = text
                    .chars()
                    .next()
                    .filter(|c| !c.is_alphanumeric() && !c.is_ascii_graphic());
                let codepoint = first.map_or_else(String::new, |c| {
                    format!(" (starting with U+{:04X})", c as u32)
                });
                format!(
                    "line {line} contains `{snippet}`{codepoint} outside a comment, but {ONLY_COMMENTS}"
                )
            }
        }
    }
}

/// The first problem in `header` and its byte offset, or `None` if `header`
/// consists solely of rustc whitespace and plain comments.
// SPEC §11.6: the comment and doc-comment rules follow rustc's lexer, so an
// accepted header lexes to an empty token stream.
fn scan_header(header: &str) -> Option<(usize, HeaderProblem)> {
    if let Some((offset, c)) = header.char_indices().find(|&(_, c)| is_text_direction(c)) {
        return Some((offset, HeaderProblem::TextDirection(c)));
    }
    let mut offset = 0;
    while let Some(c) = header[offset..].chars().next() {
        let rest = &header[offset..];
        if rest.starts_with("//") || rest.starts_with("/*") {
            let len = if rest.starts_with("//") {
                rest.find('\n').unwrap_or(rest.len())
            } else {
                match block_comment_len(rest) {
                    Some(len) => len,
                    None => return Some((offset, HeaderProblem::UnterminatedComment)),
                }
            };
            if is_doc_comment(rest) {
                return Some((offset, HeaderProblem::DocComment));
            }
            offset += len;
        } else if is_rust_whitespace(c) {
            offset += c.len_utf8();
        } else if c.is_whitespace() {
            return Some((offset, HeaderProblem::Whitespace(c)));
        } else {
            return Some((offset, HeaderProblem::Code));
        }
    }
    None
}

/// Whether the comment `comment` starts with is a doc comment: `///` (but
/// not `////`), `//!`, `/**` (but not `/**/` or `/***`) or `/*!`.
fn is_doc_comment(comment: &str) -> bool {
    match comment.as_bytes() {
        [_, _, b'!', ..] => true,
        [b'/', b'/', b'/', rest @ ..] => rest.first() != Some(&b'/'),
        [b'/', b'*', b'*', rest @ ..] => !matches!(rest.first(), Some(b'*' | b'/')),
        _ => false,
    }
}

/// The length of the (possibly nested) block comment `s` starts with, or
/// `None` if it is not closed.
fn block_comment_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let (mut depth, mut i) = (0usize, 0);
    while i < bytes.len() {
        if bytes[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Whether rustc treats `c` as whitespace (Unicode Pattern_White_Space).
fn is_rust_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{B}'
            | '\u{C}'
            | '\r'
            | ' '
            | '\u{85}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Whether `c` is one of the codepoints rustc's deny-by-default
/// `text_direction_codepoint_in_comment` lint rejects.
fn is_text_direction(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Format `file`, prefixed with `header` if any.
fn render(file: &syn::File, header: Option<&str>) -> String {
    let source = codegen::format_file(file);
    match header {
        Some(header) => format!("{header}\n\n{source}"),
        None => source,
    }
}

/// Write `source` to `path` through a temp file in `dir`, renamed on success.
fn write_atomically(dir: &Path, path: &Path, source: &str) -> Result<(), GeneratorError> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(source.as_bytes())?;
    tmp.flush()?;
    tmp.persist(path).map_err(|e| GeneratorError::Io(e.error))?;
    Ok(())
}

/// The directory holding `path`, where its sibling temp file is created.
fn output_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Errors surfaced from any `generate*` call.
#[derive(Debug, Error, Diagnostic)]
pub enum GeneratorError {
    /// Filesystem read/write of an input or output file failed.
    #[error("I/O error")]
    Io(#[from] std::io::Error),

    /// An `.avsc` document failed to parse.
    #[error("failed to parse Avro schema from {source}")]
    SchemaParse {
        /// Origin label: `"<schemas[N]>"` for the N-th `.avsc` input, or
        /// `"<merged registry>"` for the combined cross-reference pass.
        source: String,
        /// Underlying parser error.
        #[source]
        inner: apache_avro::Error,
    },

    /// An `.avdl` document failed to parse.
    ///
    /// `avdl` does not export a concrete error type; the underlying diagnostic
    /// is preserved as a boxed `Error` for rich rendering.
    #[cfg(feature = "idl")]
    #[error("failed to parse Avro IDL from {source}")]
    IdlParse {
        /// Origin label — typically the input path.
        source: String,
        /// Underlying diagnostic from the `avdl` parser.
        #[source]
        inner: Box<dyn std::error::Error + Send + Sync>,
    },

    /// Two inputs declared the same fully-qualified name with non-equal schemas.
    #[error("duplicate name `{name}` declared in {first} and {second}")]
    DuplicateName {
        name: String,
        first: String,
        second: String,
    },

    /// A type reference could not be resolved against the merged name table.
    #[error("unresolved reference to `{name}` from {referenced_from}")]
    UnresolvedReference {
        name: String,
        referenced_from: String,
    },

    /// Input the generator cannot represent: a non-named top-level schema, a
    /// missing `name`, an unsupported union shape, or `.avdl` input
    /// without the `idl` feature.
    #[error("unsupported schema: {detail}")]
    UnsupportedSchema { detail: String },

    /// A `logicalType` annotation matched no standard logical type and no
    /// registered custom mapping. Surfaced rather than silently
    /// lowering to the base type, so a typo in either the schema or the
    /// registration is caught instead of shipping the wrong Rust type.
    #[error(
        "unknown logical type `{logical_type}` on field `{field}` of `{record}`: \
         not a standard logical type and no custom mapping is registered"
    )]
    UnknownLogicalType {
        /// The unrecognized `logicalType` name.
        logical_type: String,
        /// The field carrying the annotation.
        field: String,
        /// The enclosing record's fully-qualified name.
        record: String,
    },

    /// A custom logical type set `force_eq_hash` but is used in a
    /// `map` value position, where the field lowers to a `HashMap` that can
    /// never be `Hash` regardless of the value type. Surfaced
    /// rather than silently ignoring the flag, so the contradictory request is
    /// caught instead of quietly producing a record without the uplift.
    #[error(
        "custom logical type `{logical_type}` sets force_eq_hash but is used in a \
         map-value position on field `{field}` of `{record}`: the field is a \
         `HashMap`, which is never `Hash`"
    )]
    ForceEqHashOnMap {
        /// The `logicalType` name whose mapping forces the uplift.
        logical_type: String,
        /// The map-typed field carrying the annotation.
        field: String,
        /// The enclosing record's fully-qualified name.
        record: String,
    },

    /// A registered custom logical type supplied a `rust_type`,
    /// `converter` or `builder_with` that does not parse as a Rust path / type
    /// / token stream. Surfaced as a clean error instead of panicking codegen,
    /// since these strings come straight from the public builder API.
    #[error("invalid custom logical type for `{logical_type}`: {detail}")]
    InvalidRustType {
        /// The `logicalType` name whose mapping is invalid, or the record's
        /// fully-qualified name for a record-level mapping.
        logical_type: String,
        /// What failed to parse (the offending path and parser message).
        detail: String,
    },

    /// Two distinct Avro names fold onto the same Rust identifier after
    /// case conversion (PascalCase / snake_case) or keyword escaping, so the
    /// generated code would not compile. `kind` names the scope
    /// (e.g. `"fields in record"`, `"types in namespace"`), `scope` is the
    /// owning record / namespace / enum, and `first` / `second` are the two
    /// original Avro names that collide on `rust_ident`.
    #[error(
        "name collision: {kind} `{scope}` map `{first}` and `{second}` \
         onto the same Rust identifier `{rust_ident}`"
    )]
    NameCollision {
        /// What kind of scope the collision occurred in.
        kind: String,
        /// The owning record FQN / namespace / enum FQN / `"<root>"`.
        scope: String,
        /// The Rust identifier both Avro names converge on.
        rust_ident: String,
        /// First (earlier-declared) Avro name.
        first: String,
        /// Second (later-declared) Avro name.
        second: String,
    },

    /// The configured file header is not made up solely of plain comments.
    #[error("invalid file header: {detail}")]
    InvalidHeader {
        /// Why the header was rejected.
        detail: String,
    },

    /// Internal invariant violation while emitting `TokenStream`. Always a bug.
    /// Currently never constructed; reserved.
    #[error("internal code generation error")]
    Codegen(#[source] syn::Error),

    /// `prettyplease` failed to parse generated tokens. Always a bug.
    #[error("internal formatter error")]
    Format(#[source] syn::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Layout-insensitive check for the `Eq + Hash` derive uplift: prettyplease
    /// may wrap the derive list, and a bare `.contains("Hash")` would false-match
    /// `HashMap` / `PartialEq`. Mirrors the codegen test module's helper.
    fn has_eq_hash_uplift(src: &str) -> bool {
        let squashed: String = src.chars().filter(|c| !c.is_whitespace()).collect();
        squashed.contains("PartialEq,Eq,Hash,")
    }

    #[test]
    fn builder_accumulates_schemas() {
        let v = VanAvro::builder()
            .schema_json("{}")
            .schema_json(String::from("{}"))
            .idl_path("foo.avdl")
            .builder(true)
            .non_exhaustive(false)
            .collapse_single_union(false)
            .build();

        assert_eq!(v.schema_jsons.len(), 2);
        assert_eq!(v.idl_path.as_deref(), Some(Path::new("foo.avdl")));
        assert!(v.builder);
        assert!(!v.non_exhaustive);
        assert!(!v.collapse_single_union);
    }

    #[test]
    fn builder_defaults() {
        let v = VanAvro::builder().build();
        assert!(v.schema_jsons.is_empty());
        assert!(v.idl_path.is_none());
        assert!(!v.builder);
        assert!(
            v.non_exhaustive,
            "SPEC §2.1: non_exhaustive defaults to true"
        );
        assert!(
            v.collapse_single_union,
            "SPEC §5.6: collapse_single_union defaults to true"
        );
    }

    // SPEC §15 end-to-end: a registered custom logical type flows from the
    // public builder API through to the generated field type.
    #[test]
    fn with_logical_type_maps_field_through_public_api() {
        let src = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Link","namespace":"web","fields":[
                    {"name":"href","type":{"type":"string","logicalType":"url"}}
                ]}"#,
            )
            .with_logical_type(
                CustomLogicalType::builder("url", AvroType::String, "::url::Url").build(),
            )
            .build()
            .generate()
            .expect("generate succeeds");
        assert!(src.contains("pub href: ::url::Url"), "{src}");
    }

    // SPEC §15.4 end-to-end: a converter-backed mapping emits `serde_with`
    // glue through the public builder API.
    #[test]
    fn with_logical_type_with_converter_through_public_api() {
        let src = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Position","namespace":"geo","fields":[
                    {"name":"loc","type":{"type":"bytes","logicalType":"wgs84"}}
                ]}"#,
            )
            .with_logical_type(
                CustomLogicalType::builder("wgs84", AvroType::Bytes, "::geo::Wgs84")
                    .converter("crate::serde_wgs84::Wgs84")
                    .build(),
            )
            .build()
            .generate()
            .expect("generate succeeds");
        assert!(src.contains("pub loc: ::geo::Wgs84"), "{src}");
        assert!(src.contains("serde_as"), "{src}");
    }

    // SPEC §15.8 / §15.9 — a mapping with `builder_with` emits
    // `#[builder(with = …)]` verbatim on the matching field across bare, array,
    // and optional positions, but **only** under `--builder`; without the
    // builder derive it is a silent no-op.
    #[test]
    fn builder_with_emitted_only_under_builder() {
        // One record exercising all three container shapes (§15.3 cases 1/3/5).
        let schema = r#"{"type":"record","name":"Link","namespace":"web","fields":[
            {"name":"href","type":{"type":"string","logicalType":"url"}},
            {"name":"mirrors","type":{"type":"array","items":{"type":"string","logicalType":"url"}}},
            {"name":"canonical","type":["null",{"type":"string","logicalType":"url"}]}
        ]}"#;
        let generate = |builder: bool| {
            VanAvro::builder()
                .schema_json(schema)
                .builder(builder)
                .with_logical_type(
                    CustomLogicalType::builder("url", AvroType::String, "::url::Url")
                        .builder_with("|s: &str| ::url::Url::parse(s)")
                        .build(),
                )
                .build()
                .generate()
                .expect("generate succeeds")
        };
        let with_builder = generate(true);
        // The verbatim text appears once per position (bare / array / optional).
        assert_eq!(
            with_builder.matches("::url::Url::parse(s)").count(),
            3,
            "builder_with must be emitted verbatim in all three positions: {with_builder}"
        );
        // prettyplease may space the attribute either way depending on version.
        assert!(
            with_builder.contains("# [builder (with =")
                || with_builder.contains("#[builder(with ="),
            "builder_with must land inside a #[builder(with = …)] attr: {with_builder}"
        );
        let without_builder = generate(false);
        assert!(
            !without_builder.contains("builder"),
            "builder_with must be a silent no-op without --builder: {without_builder}"
        );
    }

    // SPEC §15.3 case 6 / §15.9 — `builder_with` is deliberately **not**
    // emitted for a mapping that only lands on a multi-variant union arm. The
    // field is typed by the generated `{Record}Union` enum, so there is no
    // setter the registered text could satisfy; the arm is an enum variant,
    // which `bon` gives no setter at all. The arm still gets the mapped type,
    // so this pins the *absence* of the builder attribute rather than the
    // absence of the mapping.
    #[test]
    fn builder_with_is_dropped_on_a_union_arm() {
        let src = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Link","namespace":"web","fields":[
                    {"name":"target","type":[
                        "null",
                        {"type":"string","logicalType":"url"},
                        "int"
                    ]},
                    {"name":"label","type":"string"}
                ]}"#,
            )
            .builder(true)
            .with_logical_type(
                CustomLogicalType::builder("url", AvroType::String, "::url::Url")
                    .builder_with("|s: &str| ::url::Url::parse(s)")
                    .build(),
            )
            .build()
            .generate()
            .expect("generate succeeds");
        assert!(
            src.contains("String(::url::Url)"),
            "the arm must still take the mapped type: {src}"
        );
        assert!(
            !src.contains("::url::Url::parse(s)"),
            "builder_with has no home in arm position and must be dropped: {src}"
        );
        // Sanity: the record does derive a builder, so the absence above is the
        // arm limit rather than a missing derive.
        assert!(src.contains("::bon::Builder"), "{src}");
    }

    // SPEC §15.9 — a `builder_with` and a field `default` merge into one
    // `#[builder(with = …, default = …)]` attribute (the same per-field merge
    // vanavro already performs for `into` / `default`).
    #[test]
    fn builder_with_merges_with_default() {
        let src = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Link","namespace":"web","fields":[
                    {"name":"href","type":{"type":"string","logicalType":"url"},
                     "default":"https://example.com/"}
                ]}"#,
            )
            .builder(true)
            .with_logical_type(
                CustomLogicalType::builder("url", AvroType::String, "::url::Url")
                    .builder_with("|s: &str| ::url::Url::parse(s)")
                    .build(),
            )
            .build()
            .generate()
            .expect("generate succeeds");
        // Both parts must live in a single #[builder(...)] attribute.
        let squashed: String = src.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            squashed.contains("#[builder(with=|s:&str|::url::Url::parse(s),default="),
            "with + default must merge into one attribute: {src}"
        );
    }

    // SPEC §15.9 — a `builder_with` text that does not even tokenize surfaces a
    // clean [`GeneratorError::InvalidRustType`], never a downstream `Format`
    // panic (the text comes straight from the public builder API).
    #[test]
    fn invalid_builder_with_errors_cleanly() {
        let err = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Link","namespace":"web","fields":[
                    {"name":"href","type":{"type":"string","logicalType":"url"}}
                ]}"#,
            )
            .builder(true)
            // An unbalanced delimiter cannot tokenize.
            .with_logical_type(
                CustomLogicalType::builder("url", AvroType::String, "::url::Url")
                    .builder_with("|s: &str| (::url::Url::parse(s)")
                    .build(),
            )
            .build()
            .generate()
            .expect_err("unparseable builder_with must error, not panic");
        match err {
            GeneratorError::InvalidRustType {
                logical_type,
                detail,
            } => {
                assert_eq!(logical_type, "url");
                assert!(detail.contains("builder_with"), "{detail}");
            }
            other => panic!("expected InvalidRustType, got {other:?}"),
        }
    }

    // SPEC §11.1 + §15: a custom-logical field's mapped Rust type is opaque, so
    // by default it blocks the owning record's `Eq + Hash` uplift. Setting
    // `force_eq_hash(true)` on the registration restores it. The single-field
    // record would otherwise qualify (a bare `string`), isolating the override.
    #[test]
    fn force_eq_hash_restores_uplift_for_custom_logical_field() {
        let schema = r#"{"type":"record","name":"Link","namespace":"web","fields":[
            {"name":"href","type":{"type":"string","logicalType":"url"}}
        ]}"#;
        let generate = |force_eq_hash: bool| {
            VanAvro::builder()
                .schema_json(schema)
                .with_logical_type(
                    CustomLogicalType::builder("url", AvroType::String, "::url::Url")
                        .force_eq_hash(force_eq_hash)
                        .build(),
                )
                .build()
                .generate()
                .expect("generate succeeds")
        };
        assert!(
            !has_eq_hash_uplift(&generate(false)),
            "opaque custom-logical field must block the uplift by default"
        );
        assert!(
            has_eq_hash_uplift(&generate(true)),
            "force_eq_hash(true) must restore the uplift"
        );
    }

    // A converter-backed mapping with `force_eq_hash(true)` must emit both the
    // `#[serde_as]` glue (SPEC §15.4) and the `Eq + Hash` uplift (SPEC §11.1).
    #[test]
    fn converter_with_force_eq_hash_emits_serde_as_and_uplift() {
        let src = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Position","namespace":"geo","fields":[
                    {"name":"loc","type":{"type":"bytes","logicalType":"wgs84"}}
                ]}"#,
            )
            .with_logical_type(
                CustomLogicalType::builder("wgs84", AvroType::Bytes, "::geo::Wgs84")
                    .converter("crate::serde_wgs84::Wgs84")
                    .force_eq_hash(true)
                    .build(),
            )
            .build()
            .generate()
            .expect("generate succeeds");
        assert!(src.contains("serde_as"), "{src}");
        assert!(has_eq_hash_uplift(&src), "force_eq_hash must uplift: {src}");
    }

    // SPEC §15.6 — a registered `rust_type` that does not parse as a Rust path
    // must surface a clean [`GeneratorError::InvalidRustType`], never panic
    // codegen (the string comes straight from the public builder API).
    #[test]
    fn invalid_rust_type_path_errors_cleanly() {
        let err = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Link","namespace":"web","fields":[
                    {"name":"href","type":{"type":"string","logicalType":"url"}}
                ]}"#,
            )
            // Deliberately unparseable as a Rust path.
            .with_logical_type(
                CustomLogicalType::builder("url", AvroType::String, "not a::valid path!!!").build(),
            )
            .build()
            .generate()
            .expect_err("invalid rust_type must error, not panic");
        match err {
            GeneratorError::InvalidRustType {
                logical_type,
                detail,
            } => {
                assert_eq!(logical_type, "url");
                assert!(detail.contains("rust_type"), "{detail}");
            }
            other => panic!("expected InvalidRustType, got {other:?}"),
        }
    }

    // SPEC §15.6 — an invalid `converter_type` is likewise a clean error.
    #[test]
    fn invalid_converter_type_path_errors_cleanly() {
        let err = VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"Position","namespace":"geo","fields":[
                    {"name":"loc","type":{"type":"string","logicalType":"wgs84"}}
                ]}"#,
            )
            .with_logical_type(
                CustomLogicalType::builder("wgs84", AvroType::String, "::geo::Wgs84")
                    .converter("this is::not a converter!!!")
                    .build(),
            )
            .build()
            .generate()
            .expect_err("invalid converter_type must error, not panic");
        match err {
            // `::geo::Wgs84` is a valid rust_type, so the *converter* must be the
            // culprit — assert that, so the test can't pass for the wrong reason.
            GeneratorError::InvalidRustType {
                logical_type,
                detail,
            } => {
                assert_eq!(logical_type, "wgs84");
                assert!(detail.contains("converter_type"), "{detail}");
            }
            other => panic!("expected InvalidRustType, got {other:?}"),
        }
    }

    // SPEC §15.3 case 2 + §15.6 — a record-level logical type (the suppressed-
    // record path, distinct from the field-level path above) with an invalid
    // `rust_type` must also error cleanly rather than panic.
    #[test]
    fn invalid_record_level_rust_type_errors_cleanly() {
        let err = VanAvro::builder()
            // `Geo` carries a record-level `logicalType`, so its struct is
            // suppressed. Reaching the suppressed-record path
            // (`parse_suppressed_rust_type`) needs a position none of the §15.3
            // detectors cover, since each of those resolves the mapping — and
            // its converter — itself. A *nested* array qualifies: the array-item
            // detector (case 3) reads the outer array's items, which is the
            // inner array node and carries no annotation, so the inner `Geo`
            // ref is only resolved during type lowering.
            .schema_json(
                r#"{"type":"record","name":"Geo","namespace":"g","logicalType":"wgs84","fields":[
                    {"name":"lat","type":"double"},
                    {"name":"lon","type":"double"}
                ]}"#,
            )
            .schema_json(
                r#"{"type":"record","name":"Route","namespace":"g","fields":[
                    {"name":"legs","type":{"type":"array","items":{
                        "type":"array","items":"g.Geo"
                    }}}
                ]}"#,
            )
            // Record-level mapping (AvroType::Record) with an unparseable type.
            .with_logical_type(
                CustomLogicalType::builder("wgs84", AvroType::Record, "not a::type!!!").build(),
            )
            .build()
            .generate()
            .expect_err("invalid record-level rust_type must error, not panic");
        match err {
            GeneratorError::InvalidRustType {
                logical_type,
                detail,
            } => {
                assert_eq!(logical_type, "g.Geo");
                assert!(detail.contains("record-level"), "{detail}");
            }
            other => panic!("expected InvalidRustType, got {other:?}"),
        }
    }

    // SPEC §8.2 happy path — `generate_to_path` writes the formatted source
    // to the requested path.
    #[test]
    fn generate_to_path_writes_source_at_target() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("generated.rs");
        VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"R","namespace":"t","fields":[{"name":"x","type":"int"}]}"#,
            )
            .build()
            .generate_to_path(&target)
            .expect("generate_to_path succeeds");
        let written = std::fs::read_to_string(&target).expect("read back");
        assert!(written.contains("pub mod t {"), "{written}");
        assert!(written.contains("pub struct R"), "{written}");
        assert!(written.contains("pub x: i32"), "{written}");
        assert!(
            !tmp.path().join("generated").exists(),
            "an unsplit output must not create a module directory"
        );
    }

    // SPEC §8.3 — `generate_to_tree` writes the root module to the requested path and
    // each namespace module to its own file under `<stem>/`, wired up with
    // `#[path]` declarations relative to the declaring file.
    #[test]
    fn generate_to_tree_splits_modules_into_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("generated.rs");
        VanAvro::builder()
            .schema_json(r#"{"type":"record","name":"Root","fields":[{"name":"x","type":"int"}]}"#)
            .schema_json(
                r#"{"type":"record","name":"Deep","namespace":"com.example","fields":[
                    {"name":"e","type":"com.E"}
                ]}"#,
            )
            .schema_json(r#"{"type":"enum","name":"E","namespace":"com","symbols":["A"]}"#)
            .build()
            .generate_to_tree(&target)
            .expect("generate_to_tree succeeds");

        let read = |p: &Path| {
            std::fs::read_to_string(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
        };
        let root = read(&target);
        assert!(root.contains("pub struct Root"), "{root}");
        assert!(
            root.contains("#[path = \"generated/com.rs\"]\npub mod com;"),
            "{root}"
        );
        assert!(!root.contains("pub enum E"), "{root}");

        let com = read(&tmp.path().join("generated/com.rs"));
        assert!(com.contains("pub enum E"), "{com}");
        assert!(
            com.contains("#[path = \"com/example.rs\"]\npub mod example;"),
            "{com}"
        );
        assert!(!com.contains("pub struct Deep"), "{com}");

        let example = read(&tmp.path().join("generated/com/example.rs"));
        assert!(example.contains("pub struct Deep"), "{example}");
        // Cross-module references are unchanged by the split.
        assert!(example.contains("pub e: super::E"), "{example}");
    }

    // SPEC §8.2 atomicity — on codegen failure the target path must not
    // exist (no partial file left behind). We trigger the failure with a
    // multi-variant union nested inside an array, which v1 codegen rejects
    // because there's no SPEC-prescribed enum name for the inner union.
    #[test]
    fn generate_to_path_leaves_no_partial_file_on_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("should_not_exist.rs");
        let err = failing_codegen()
            .generate_to_path(&target)
            .expect_err("nested multi-variant union must fail codegen");
        assert!(matches!(err, GeneratorError::UnsupportedSchema { .. }));
        assert!(
            !target.exists(),
            "target path must not exist after failure: {target:?}"
        );
    }

    // SPEC §8.2 / §8.3 — likewise for a tree output: neither the root nor
    // the module directory may exist after a codegen failure.
    #[test]
    fn generate_to_tree_leaves_no_partial_file_on_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("should_not_exist.rs");
        let err = failing_codegen()
            .generate_to_tree(&target)
            .expect_err("nested multi-variant union must fail codegen");
        assert!(matches!(err, GeneratorError::UnsupportedSchema { .. }));
        assert!(
            !target.exists(),
            "target path must not exist after failure: {target:?}"
        );
        let module_dir = tmp.path().join("should_not_exist");
        assert!(
            !module_dir.exists(),
            "module directory must not exist after failure: {module_dir:?}"
        );
    }

    const HEADER_SCHEMA: &str =
        r#"{"type":"record","name":"R","namespace":"t","fields":[{"name":"x","type":"int"}]}"#;

    // SPEC §11.6 — the header is emitted verbatim, trailing whitespace
    // trimmed, followed by one blank line before the first item.
    #[test]
    fn header_is_prepended_verbatim() {
        let header = "// SPDX-License-Identifier: MIT\n/* Copyright\n * Acme */\n\n";
        let plain = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .generate()
            .expect("generate succeeds");
        let src = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header(header)
            .generate()
            .expect("generate succeeds");
        assert_eq!(src, format!("{}\n\n{plain}", header.trim_end()));
        assert!(lexes_to_nothing(header), "oracle disagrees: {header:?}");
    }

    // SPEC §11.6 — the header's own line endings are kept, but the separator
    // and the generated items always use `\n`, so a CRLF header yields mixed
    // line endings (which rustc accepts).
    #[test]
    fn crlf_header_keeps_its_line_endings() {
        let plain = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .generate()
            .expect("generate succeeds");
        let src = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header("// a\r\n/* b */\r\n\r\n")
            .generate()
            .expect("generate succeeds");
        assert_eq!(src, format!("// a\r\n/* b */\n\n{plain}"));
    }

    /// Whether proc-macro2 lexes `header` to an empty token stream, i.e. sees
    /// only comments and whitespace. An oracle independent of `scan_header`.
    fn lexes_to_nothing(header: &str) -> bool {
        header
            .parse::<proc_macro2::TokenStream>()
            .is_ok_and(|tokens| tokens.is_empty())
    }

    // SPEC §11.6 — a blank header is no header.
    #[test]
    fn blank_header_is_ignored() {
        let plain = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .generate()
            .expect("generate succeeds");
        let src = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header(" \n\t\n")
            .generate()
            .expect("generate succeeds");
        assert_eq!(src, plain);
    }

    // SPEC §11.6 / §8.1 — anything but plain comments is rejected with an
    // error naming the line, by every entry point, before any file is written
    // (SPEC §8.2).
    #[test]
    fn invalid_header_is_rejected_before_writing() {
        const ONLY: &str = "only plain `//` or `/* */` comments are allowed";
        let doc = format!(
            "line 1 contains a doc comment (`///`, `//!`, `/** */` or `/*! */`), but {ONLY}"
        );
        let unterminated = |line: u32| {
            format!("the block comment starting on line {line} is never closed with `*/`")
        };
        let whitespace = |line: u32, codepoint: &str| {
            format!(
                "line {line} contains U+{codepoint} outside a comment, which Rust does not \
                 accept as whitespace"
            )
        };
        let direction = |line: u32, codepoint: &str| {
            format!(
                "line {line} contains U+{codepoint}, a text direction codepoint that rustc \
                 rejects even inside comments (lint `text_direction_codepoint_in_comment`)"
            )
        };
        let code = |line: u32, snippet: &str| {
            format!("line {line} contains `{snippet}` outside a comment, but {ONLY}")
        };
        let invisible = |line: u32, snippet: &str, codepoint: &str| {
            format!(
                "line {line} contains `{snippet}` (starting with U+{codepoint}) outside a \
                 comment, but {ONLY}"
            )
        };
        // The last element is whether proc-macro2's lexer, as an independent
        // oracle, sees nothing but comments and whitespace. It only disagrees
        // where the header is valid Rust tokens but rustc rejects it anyway:
        // Unicode whitespace that is not Pattern_White_Space outside comments,
        // and text direction codepoints inside comments.
        let cases = [
            ("/// outer doc", doc.clone(), false),
            ("///", doc.clone(), false),
            ("//! inner doc", doc.clone(), false),
            ("/** block doc */", doc.clone(), false),
            ("/*! inner block doc */", doc.clone(), false),
            (
                "// ok\n/* ok */ /// doc",
                doc.replace("line 1", "line 2"),
                false,
            ),
            (
                "#![allow(clippy::all)]",
                code(1, "#![allow(clippy::all)]"),
                false,
            ),
            (
                "// License\nCopyright Acme\n// end",
                code(2, "Copyright Acme"),
                false,
            ),
            (
                "/* a */ x /* unterminated",
                code(1, "x /* unterminated"),
                false,
            ),
            ("// a\n\n/* unterminated\n// b", unterminated(3), false),
            ("/* a /* nested */", unterminated(1), false),
            ("/** unterminated doc", unterminated(1), false),
            ("// a\n\u{a0}\n// b", whitespace(2, "00A0"), true),
            ("/* a */\u{3000}/* b */", whitespace(1, "3000"), true),
            ("/* a */\u{3000}", whitespace(1, "3000"), true),
            ("\u{a0}", whitespace(1, "00A0"), true),
            ("// a\n// b \u{202E}c", direction(2, "202E"), true),
            ("/* \u{2066} */", direction(1, "2066"), true),
            (
                "// a\n\u{200B}// b",
                invisible(2, "\u{200B}// b", "200B"),
                false,
            ),
            (
                "\u{feff}\u{feff}// a second BOM is not stripped",
                invisible(1, "\u{feff}// a second BOM is not stripped", "FEFF"),
                false,
            ),
        ];
        let check = |header: &str, expected: &str, err: GeneratorError| {
            let GeneratorError::InvalidHeader { detail } = &err else {
                panic!("{header:?}: expected InvalidHeader, got {err:?}");
            };
            assert_eq!(detail, expected, "{header:?}");
            assert_eq!(err.to_string(), format!("invalid file header: {expected}"));
        };
        for (header, expected, lexes_clean) in &cases {
            assert_eq!(lexes_to_nothing(header), *lexes_clean, "{header:?}");
            let generator = VanAvro::builder()
                .schema_json(HEADER_SCHEMA)
                .header(*header)
                .build();
            check(header, expected, generator.generate().expect_err(header));

            let tmp = tempfile::tempdir().expect("tempdir");
            let target = tmp.path().join("generated.rs");
            let err = generator.generate_to_path(&target).expect_err(header);
            check(header, expected, err);
            let err = generator.generate_to_tree(&target).expect_err(header);
            check(header, expected, err);
            let written: Vec<_> = std::fs::read_dir(tmp.path())
                .expect("read tempdir")
                .collect();
            assert!(written.is_empty(), "{header:?}: wrote {written:?}");
        }
    }

    // SPEC §11.6 — the header is validated before the schemas are processed,
    // so a bad header is reported even when codegen would also fail.
    #[test]
    fn invalid_header_is_reported_before_codegen_errors() {
        let mut generator = failing_codegen();
        assert!(
            !matches!(
                generator.generate(),
                Err(GeneratorError::InvalidHeader { .. }) | Ok(_)
            ),
            "the schema alone must fail codegen"
        );
        generator.header = Some("Copyright Acme".to_owned());
        assert!(matches!(
            generator.generate(),
            Err(GeneratorError::InvalidHeader { .. })
        ));
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("generated.rs");
        assert!(matches!(
            generator.generate_to_path(&target),
            Err(GeneratorError::InvalidHeader { .. })
        ));
        assert!(matches!(
            generator.generate_to_tree(&target),
            Err(GeneratorError::InvalidHeader { .. })
        ));
    }

    // SPEC §11.6 — non-Pattern_White_Space whitespace is fine inside comments,
    // including nested block comments and line comments ending at EOF, and is
    // not trimmed there; `/**/`, `/***/` and `////` are plain comments, not doc
    // comments.
    #[test]
    fn plain_comments_are_accepted() {
        let header = "/* a /* \u{a0} */ \u{3000} */\n//\u{a0}x\n\u{2028}/**/ /***/ /**** x ****/\n\
                      /*/ */ //// rule\r\n// LRM \u{200E} is fine\n// end\u{3000}";
        let src = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header(header)
            .generate()
            .expect("generate succeeds");
        assert!(src.starts_with(&format!("{header}\n\n")), "{src}");
        assert!(lexes_to_nothing(header), "oracle disagrees: {header:?}");
    }

    // SPEC §11.6 — a leading byte-order mark is dropped, not emitted.
    #[test]
    fn leading_bom_is_stripped() {
        let src = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header("\u{feff}// SPDX-License-Identifier: MIT\n")
            .generate()
            .expect("generate succeeds");
        assert!(
            src.starts_with("// SPDX-License-Identifier: MIT\n\npub mod t {"),
            "{src}"
        );
        let blank = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header("\u{feff}\n")
            .generate()
            .expect("generate succeeds");
        assert!(blank.starts_with("pub mod t {"), "{blank}");
    }

    // SPEC §11.6 — the error quotes a bounded snippet, not the whole line.
    #[test]
    fn invalid_header_error_is_truncated() {
        let header = "Licensed under the Apache License. ".repeat(50);
        let err = VanAvro::builder()
            .schema_json(HEADER_SCHEMA)
            .header(header)
            .generate()
            .expect_err("bare text is rejected");
        let GeneratorError::InvalidHeader { detail } = &err else {
            panic!("expected InvalidHeader, got {err:?}");
        };
        assert_eq!(
            detail,
            "line 1 contains `Licensed under the Apache License. Licen…` outside a \
             comment, but only plain `//` or `/* */` comments are allowed"
        );
    }

    // SPEC §8.3 / §11.6 — every file of a split output carries the header.
    #[test]
    fn header_is_written_to_every_split_file() {
        const FILES: [&str; 3] = [
            "generated.rs",
            "generated/com.rs",
            "generated/com/example.rs",
        ];
        let header = "// SPDX-License-Identifier: MIT";
        let tree = |header: Option<&str>| {
            let tmp = tempfile::tempdir().expect("tempdir");
            VanAvro::builder()
                .schema_json(
                    r#"{"type":"record","name":"Root","fields":[{"name":"x","type":"int"}]}"#,
                )
                .schema_json(
                    r#"{"type":"record","name":"Deep","namespace":"com.example","fields":[
                        {"name":"x","type":"int"}
                    ]}"#,
                )
                .maybe_header(header)
                .build()
                .generate_to_tree(tmp.path().join("generated.rs"))
                .expect("generate_to_tree succeeds");
            FILES.map(|file| std::fs::read_to_string(tmp.path().join(file)).expect(file))
        };
        let with = tree(Some(header));
        let without = tree(None);
        for ((file, with), without) in FILES.iter().zip(with).zip(without) {
            assert_eq!(with, format!("{header}\n\n{without}"), "{file}");
        }
    }

    fn failing_codegen() -> VanAvro {
        VanAvro::builder()
            .schema_json(
                r#"{"type":"record","name":"R","namespace":"t","fields":[
                    {"name":"x","type":{"type":"array","items":["int","string","long"]}}
                ]}"#,
            )
            .build()
    }
}
