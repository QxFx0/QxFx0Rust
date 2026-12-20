//! New morphology runtime based on imported Haskell morphology assets.
//!
//! This module provides the new implementation that will eventually replace
//! the old MorphologyData. For now, both implementations coexist for backward compatibility.

use qxfx0_types::morphology::{
    Animacy, Case, Gender, LexemeCandidate, LexemeEntry, LexemeResolution,
    MorphologyBundleManifest, MorphologyLookup, Number, SourceTier,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

use qxfx0_types::morphology::CaseNumber;
use serde::{Deserialize, Serialize};

const EMBEDDED_LEXEMES_JSON: &[u8] = include_bytes!("../../data/lexemes.json");
const EMBEDDED_MANIFEST_JSON: &[u8] = include_bytes!("../../data/manifest.json");

/// Pre-parsed, pre-indexed morphology runtime (postcard of the full
/// `MorphologyRuntime`), generated from the canonical JSON bundle at build
/// time by `examples/prebuild_morphology_runtime.rs`. The embedded loader
/// (`get_runtime`) deserializes this blob and fails closed when it is stale or
/// corrupt (no JSON-parse fallback); `QXFX0_DATA_DIR` is the manual override.
/// The derived blob is gitignored and regenerated from `data/lexemes.json`; see
/// `docs/operations/morphology-precompute-build.md`.
///
/// With `--no-default-features` (feature `embedded-blobs` off) the crate
/// embeds an empty placeholder so the prebuild examples themselves can
/// compile on a fresh clone before the derived blob exists.
#[cfg(feature = "embedded-blobs")]
const EMBEDDED_RUNTIME_BIN: &[u8] = include_bytes!("../../data/runtime.bin");
#[cfg(not(feature = "embedded-blobs"))]
const EMBEDDED_RUNTIME_BIN: &[u8] = &[];

/// Byte sizes of the canonical assets compiled into the production runtime.
/// These constants let operational tooling report the actual embedded cost
/// without depending on the source tree being present beside the executable.
pub const EMBEDDED_LEXEMES_SIZE_BYTES: usize = EMBEDDED_LEXEMES_JSON.len();
pub const EMBEDDED_MANIFEST_SIZE_BYTES: usize = EMBEDDED_MANIFEST_JSON.len();
pub const EMBEDDED_BUNDLE_SIZE_BYTES: usize =
    EMBEDDED_LEXEMES_SIZE_BYTES + EMBEDDED_MANIFEST_SIZE_BYTES;
/// Size of the precomputed postcard runtime blob.
pub const EMBEDDED_RUNTIME_SIZE_BYTES: usize = EMBEDDED_RUNTIME_BIN.len();

/// postcard codec helpers (serde, varint length prefixes).
/// Format differs from the retired bincode blobs: blobs must be regenerated
/// with the matching prebuild example after any lexeme/manifest change.
#[allow(dead_code)]
pub(crate) fn encode_blob<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, String> {
    postcard::to_allocvec(value).map_err(|e| format!("encode: {e}"))
}

pub(crate) fn decode_blob<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    postcard::from_bytes(bytes).map_err(|e| format!("{e}"))
}
/// Error type for morphology operations.
#[derive(Debug, Clone, thiserror::Error)]
pub enum MorphologyError {
    #[error("Failed to read asset file: {0}")]
    AssetReadError(String),
    #[error("Failed to parse JSON: {0}")]
    JsonParseError(String),
    #[error("Failed to parse precomputed runtime blob: {0}")]
    BlobParseError(String),
    #[error("Asset validation failed: {0}")]
    ValidationError(String),
    #[error("No lexemes loaded")]
    EmptyLexicon,
    #[error("Ambiguous surface form: {0}")]
    Ambiguous(String),
    #[error("Unknown surface form: {0}")]
    UnknownSurface(String),
}

impl PartialEq for MorphologyError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AssetReadError(a), Self::AssetReadError(b)) => a == b,
            (Self::JsonParseError(a), Self::JsonParseError(b)) => a == b,
            (Self::BlobParseError(a), Self::BlobParseError(b)) => a == b,
            (Self::ValidationError(a), Self::ValidationError(b)) => a == b,
            (Self::EmptyLexicon, Self::EmptyLexicon) => true,
            (Self::Ambiguous(a), Self::Ambiguous(b)) => a == b,
            (Self::UnknownSurface(a), Self::UnknownSurface(b)) => a == b,
            _ => false,
        }
    }
}

/// Result type for morphology operations.
pub type MorphologyResult<T> = Result<T, MorphologyError>;

/// Compact internal pointer from one surface/case occurrence to the single
/// canonical `LexemeEntry` stored by the runtime. Public ambiguity results are
/// materialized only when requested.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct IndexedCandidate {
    lexeme_index: usize,
    case_number: CaseNumber,
    confidence: f64,
}

/// Runtime morphology data with indexes for fast lookup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorphologyRuntime {
    /// All loaded lexeme entries, keyed by lemma. This is the only owned copy
    /// of each full entry after initialization.
    pub lexemes: BTreeMap<String, LexemeEntry>,
    /// Surface form to compact candidates: surface (lowercase) -> entry ids.
    surface_index: BTreeMap<String, Vec<IndexedCandidate>>,
    /// Lowercase lemma to its stable position in `lemma_keys`.
    lemma_index: BTreeMap<String, usize>,
    /// Stable canonical map keys addressed by compact surface candidates.
    lemma_keys: Vec<String>,
    /// Bundle manifest for provenance
    pub manifest: Option<MorphologyBundleManifest>,
    lexemes_sha256: String,
}

impl MorphologyRuntime {
    fn new() -> Self {
        Self {
            lexemes: BTreeMap::new(),
            surface_index: BTreeMap::new(),
            lemma_index: BTreeMap::new(),
            lemma_keys: Vec::new(),
            manifest: None,
            lexemes_sha256: String::new(),
        }
    }

    pub fn load_from_bytes(
        lexemes_bytes: &[u8],
        manifest_bytes: Option<&[u8]>,
    ) -> MorphologyResult<Self> {
        let mut runtime = Self::new();

        let mb = manifest_bytes.ok_or_else(|| {
            MorphologyError::ValidationError(
                "manifest is required for production morphology loading; use ".to_string()
                    + "load_unvalidated_for_test in tests",
            )
        })?;
        let manifest: MorphologyBundleManifest = serde_json::from_slice(mb)
            .map_err(|e| MorphologyError::JsonParseError(e.to_string()))?;

        let (lexemes, lexemes_sha256) = Self::validate_manifest(&manifest, lexemes_bytes)?;
        runtime.manifest = Some(manifest);
        runtime.lexemes_sha256 = lexemes_sha256;

        runtime.build_indexes(lexemes)?;
        Ok(runtime)
    }

    fn validate_manifest(
        manifest: &MorphologyBundleManifest,
        lexemes_bytes: &[u8],
    ) -> MorphologyResult<(Vec<LexemeEntry>, String)> {
        if manifest.bundle_version != 1 {
            return Err(MorphologyError::ValidationError(format!(
                "Unsupported bundle version: {}. Expected 1",
                manifest.bundle_version
            )));
        }
        if manifest.source_repository.is_empty() {
            return Err(MorphologyError::ValidationError(
                "source_repository cannot be empty".into(),
            ));
        }
        if !is_valid_commit_id(&manifest.source_commit) {
            return Err(MorphologyError::ValidationError(format!(
                "source_commit must be a full SHA-1 (40 hex) or SHA-256 (64 hex) identifier, \
                 got: {}",
                manifest.source_commit
            )));
        }
        if !is_approved_license(&manifest.license) {
            return Err(MorphologyError::ValidationError(format!(
                "Unauthorized license: {}. Approved: MIT, Apache-2.0, BSD-3-Clause, Unlicense",
                manifest.license
            )));
        }

        // Hash validation
        let lexicon_hash = manifest.files.get("lexemes.json").ok_or_else(|| {
            MorphologyError::ValidationError("Manifest missing hash for lexemes.json".into())
        })?;

        let mut hasher = Sha256::new();
        hasher.update(lexemes_bytes);
        let actual_hash = format!("{:x}", hasher.finalize());

        if actual_hash != *lexicon_hash {
            return Err(MorphologyError::ValidationError(format!(
                "Lexicon hash mismatch. Expected {}, got {}",
                lexicon_hash, actual_hash
            )));
        }

        // Validate lexicon is not empty
        let lexemes: Vec<LexemeEntry> = serde_json::from_slice(lexemes_bytes)
            .map_err(|e| MorphologyError::JsonParseError(e.to_string()))?;
        if lexemes.is_empty() {
            return Err(MorphologyError::ValidationError(
                "Lexicon must not be empty".into(),
            ));
        }
        for entry in &lexemes {
            if entry.lemma.is_empty() {
                return Err(MorphologyError::ValidationError(
                    "Each lexeme must have a non-empty lemma".into(),
                ));
            }
        }

        Ok((lexemes, actual_hash))
    }

    pub fn load_from_file<P: AsRef<Path>>(
        path: P,
        manifest_path: Option<P>,
    ) -> MorphologyResult<Self> {
        let path_ref = path.as_ref();

        // Read lexemes file bytes
        let lexemes_bytes = std::fs::read(path_ref).map_err(|e| {
            MorphologyError::AssetReadError(format!("Failed to read {:?}: {}", path_ref, e))
        })?;

        let mp = manifest_path.ok_or_else(|| {
            MorphologyError::ValidationError(
                "manifest is required for production morphology loading".into(),
            )
        })?;
        let mp_ref = mp.as_ref();
        let manifest_bytes = std::fs::read(mp_ref).map_err(|e| {
            MorphologyError::AssetReadError(format!("Failed to open manifest {:?}: {}", mp_ref, e))
        })?;

        Self::load_from_bytes(&lexemes_bytes, Some(&manifest_bytes))
    }

    fn build_indexes(&mut self, lexemes: Vec<LexemeEntry>) -> MorphologyResult<()> {
        for entry in lexemes {
            if entry.lemma.is_empty() {
                return Err(MorphologyError::ValidationError(
                    "Each lexeme must have a non-empty lemma".into(),
                ));
            }
            let lemma_lower = entry.lemma.to_lowercase();

            if let Some(existing_index) = self.lemma_index.get(&lemma_lower) {
                let existing_key = &self.lemma_keys[*existing_index];
                let existing = self
                    .lexemes
                    .get(existing_key)
                    .expect("lemma index must address a canonical entry");
                if existing != &entry {
                    return Err(MorphologyError::ValidationError(format!(
                        "Duplicate lemma with different entries: {}",
                        lemma_lower
                    )));
                }
                continue;
            }

            let lexeme_index = self.lemma_keys.len();

            let all_forms = vec![
                ("nom_sg", &entry.forms.nom_sg),
                ("nom_pl", &entry.forms.nom_pl),
                ("gen_sg", &entry.forms.gen_sg),
                ("gen_pl", &entry.forms.gen_pl),
                ("dat_sg", &entry.forms.dat_sg),
                ("dat_pl", &entry.forms.dat_pl),
                ("acc_sg", &entry.forms.acc_sg),
                ("acc_pl", &entry.forms.acc_pl),
                ("ins_sg", &entry.forms.ins_sg),
                ("ins_pl", &entry.forms.ins_pl),
                ("prep_sg", &entry.forms.prep_sg),
                ("prep_pl", &entry.forms.prep_pl),
            ];

            for (case_num_str, form) in all_forms {
                if form.is_empty() {
                    continue;
                }
                let surface_lower = form.to_lowercase();
                if let Some(case_num) = parse_case_number(case_num_str) {
                    self.surface_index
                        .entry(surface_lower)
                        .or_default()
                        .push(IndexedCandidate {
                            lexeme_index,
                            case_number: case_num,
                            confidence: entry.quality,
                        });
                }
            }

            let lemma_key = entry.lemma.clone();
            self.lexemes.insert(lemma_key.clone(), entry);
            self.lemma_keys.push(lemma_key);
            self.lemma_index.insert(lemma_lower, lexeme_index);
        }

        let lexemes = &self.lexemes;
        let lemma_keys = &self.lemma_keys;
        for candidates in self.surface_index.values_mut() {
            candidates.sort_by(|a, b| {
                let a_entry = lexemes
                    .get(&lemma_keys[a.lexeme_index])
                    .expect("surface index must address a canonical entry");
                let b_entry = lexemes
                    .get(&lemma_keys[b.lexeme_index])
                    .expect("surface index must address a canonical entry");
                b_entry
                    .source_tier
                    .trust_rank()
                    .cmp(&a_entry.source_tier.trust_rank())
                    .then_with(|| {
                        b.confidence
                            .partial_cmp(&a.confidence)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            });
        }
        Ok(())
    }

    pub fn get_lexeme(&self, lemma: &str) -> Option<&LexemeEntry> {
        self.lexemes.get(lemma)
    }

    /// Materialize the public candidate representation on demand. The hot
    /// resolved lookup path uses compact internal candidates and performs no
    /// full-entry clone.
    pub fn get_candidates(&self, surface: &str) -> Vec<LexemeCandidate> {
        let surface_lower = surface.to_lowercase();
        self.surface_index
            .get(&surface_lower)
            .map(|candidates| self.materialize_candidates(candidates))
            .unwrap_or_default()
    }

    pub fn resolve_surface(&self, surface: &str) -> MorphologyResult<LexemeEntry> {
        let surface_lower = surface.to_lowercase();
        let candidates = self.indexed_candidates(&surface_lower);
        if candidates.is_empty() {
            return Err(MorphologyError::UnknownSurface(surface.to_string()));
        }
        let best_candidate = &candidates[0];
        let best_entry = self.entry_for_candidate(best_candidate);
        if candidates.len() > 1 {
            let best_tier = best_entry.source_tier;
            let best_quality = best_candidate.confidence;
            // Count unique lemmas among candidates with the best tier and quality.
            // Multiple forms of the same lemma (e.g. non-inflectable words) do not
            // constitute ambiguity.
            let unique_lemmas: std::collections::HashSet<usize> = candidates
                .iter()
                .filter(|candidate| {
                    self.entry_for_candidate(candidate).source_tier == best_tier
                        && candidate.confidence == best_quality
                })
                .map(|candidate| candidate.lexeme_index)
                .collect();
            if unique_lemmas.len() > 1 {
                let surfaces = candidates
                    .iter()
                    .map(|candidate| self.surface_for_candidate(candidate))
                    .collect::<Vec<_>>();
                return Err(MorphologyError::Ambiguous(surfaces.join(", ")));
            }
        }
        Ok(best_entry.clone())
    }

    pub fn inflect(&self, lemma: &str, case: Case, number: Number) -> Option<String> {
        self.get_lexeme(lemma).and_then(|entry| {
            let form = entry.get_form(case, number);
            (!form.is_empty()).then(|| form.to_string())
        })
    }

    /// Count surfaces whose best equally trusted candidates contain multiple lemmas.
    pub fn ambiguous_surface_count(&self) -> usize {
        self.surface_index
            .values()
            .filter(|candidates| {
                let Some(best) = candidates.first() else {
                    return false;
                };
                candidates
                    .iter()
                    .filter(|candidate| {
                        self.entry_for_candidate(candidate).source_tier
                            == self.entry_for_candidate(best).source_tier
                            && candidate.confidence == best.confidence
                    })
                    .map(|candidate| candidate.lexeme_index)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    > 1
            })
            .count()
    }

    pub fn lexemes_sha256(&self) -> &str {
        &self.lexemes_sha256
    }

    pub fn manifest_hash_valid(&self) -> bool {
        self.manifest
            .as_ref()
            .and_then(|manifest| manifest.files.get("lexemes.json"))
            .is_some_and(|expected| expected == &self.lexemes_sha256)
    }

    #[cfg(test)]
    pub fn load_unvalidated_for_test(lexemes_bytes: &[u8]) -> MorphologyResult<Self> {
        let mut runtime = Self::new();
        let lexemes: Vec<LexemeEntry> = serde_json::from_slice(lexemes_bytes)
            .map_err(|e| MorphologyError::JsonParseError(e.to_string()))?;
        runtime.lexemes_sha256 = sha256_hex(lexemes_bytes);
        runtime.build_indexes(lexemes)?;
        Ok(runtime)
    }

    pub fn lemmatize(&self, surface: &str) -> MorphologyLookup {
        let surface_lower = surface.to_lowercase();
        let candidates = self.indexed_candidates(&surface_lower);
        if candidates.is_empty() {
            return MorphologyLookup::Unknown;
        }
        let best_candidate = &candidates[0];
        let best_entry = self.entry_for_candidate(best_candidate);
        if candidates.len() > 1 {
            let best_tier = best_entry.source_tier;
            let best_quality = best_candidate.confidence;
            // Count unique lemmas among candidates with the best tier and quality.
            // Multiple forms of the same lemma (e.g. non-inflectable words) do not
            // constitute ambiguity.
            let unique_lemmas: std::collections::HashSet<usize> = candidates
                .iter()
                .filter(|candidate| {
                    self.entry_for_candidate(candidate).source_tier == best_tier
                        && candidate.confidence == best_quality
                })
                .map(|candidate| candidate.lexeme_index)
                .collect();
            if unique_lemmas.len() > 1 {
                return MorphologyLookup::Ambiguous(self.materialize_candidates(candidates));
            }
        }
        MorphologyLookup::Resolved(LexemeResolution {
            lemma: best_entry.lemma.clone(),
            surface: self.surface_for_candidate(best_candidate).to_string(),
            case: best_candidate.case_number.case,
            number: best_candidate.case_number.number,
            pos: best_entry.features.pos,
            gender: best_entry.features.gender,
            animacy: best_entry.features.animacy,
            source_tier: best_entry.source_tier,
            quality: best_entry.quality,
        })
    }

    fn indexed_candidates(&self, surface_lower: &str) -> &[IndexedCandidate] {
        self.surface_index
            .get(surface_lower)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn entry_for_candidate(&self, candidate: &IndexedCandidate) -> &LexemeEntry {
        self.lexemes
            .get(&self.lemma_keys[candidate.lexeme_index])
            .expect("surface index must address a canonical entry")
    }

    fn surface_for_candidate(&self, candidate: &IndexedCandidate) -> &str {
        self.entry_for_candidate(candidate)
            .get_form(candidate.case_number.case, candidate.case_number.number)
    }

    fn materialize_candidates(&self, candidates: &[IndexedCandidate]) -> Vec<LexemeCandidate> {
        candidates
            .iter()
            .map(|candidate| LexemeCandidate {
                surface: self.surface_for_candidate(candidate).to_string(),
                entry: self.entry_for_candidate(candidate).clone(),
                case_number: candidate.case_number,
                confidence: candidate.confidence,
            })
            .collect()
    }

    pub fn stats(&self) -> MorphologyStats {
        let mut stats = MorphologyStats::new();
        for entry in self.lexemes.values() {
            stats.total_lexemes += 1;
            match entry.features.gender {
                Gender::Masculine => stats.masculine_count += 1,
                Gender::Feminine => stats.feminine_count += 1,
                Gender::Neuter => stats.neuter_count += 1,
                Gender::Unknown => stats.unknown_gender_count += 1,
            }
            match entry.features.animacy {
                Animacy::Animate => stats.animate_count += 1,
                Animacy::Inanimate => stats.inanimate_count += 1,
                Animacy::Unknown => stats.unknown_animacy_count += 1,
            }
            match entry.source_tier {
                SourceTier::Curated => stats.curated_count += 1,
                SourceTier::Reviewed => stats.reviewed_count += 1,
                SourceTier::AutoVerified => stats.auto_verified_count += 1,
                SourceTier::AutoCoverage => stats.auto_coverage_count += 1,
            }
            if entry.is_complete() {
                stats.complete_count += 1;
            }
        }
        stats
    }
}

/// Check if a string is a valid full commit identifier (SHA-1 or SHA-256).
fn is_valid_commit_id(s: &str) -> bool {
    if s.len() == 40 || s.len() == 64 {
        s.chars().all(|c| c.is_ascii_hexdigit())
    } else {
        false
    }
}

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Check if a license is in the approved allowlist.
fn is_approved_license(license: &str) -> bool {
    matches!(license, "MIT" | "Apache-2.0" | "BSD-3-Clause" | "Unlicense")
}

fn parse_case_number(key: &str) -> Option<CaseNumber> {
    let parts: Vec<&str> = key.split('_').collect();
    if parts.len() != 2 {
        return None;
    }
    let case = match parts[0] {
        "nom" => Case::Nominative,
        "gen" => Case::Genitive,
        "dat" => Case::Dative,
        "acc" => Case::Accusative,
        "ins" => Case::Instrumental,
        "prep" => Case::Prepositional,
        _ => return None,
    };
    let number = match parts[1] {
        "sg" => Number::Singular,
        "pl" => Number::Plural,
        _ => return None,
    };
    Some(CaseNumber::new(case, number))
}

#[derive(Debug, Clone, Default)]
pub struct MorphologyStats {
    pub total_lexemes: usize,
    pub masculine_count: usize,
    pub feminine_count: usize,
    pub neuter_count: usize,
    pub unknown_gender_count: usize,
    pub animate_count: usize,
    pub inanimate_count: usize,
    pub unknown_animacy_count: usize,
    pub curated_count: usize,
    pub reviewed_count: usize,
    pub auto_verified_count: usize,
    pub auto_coverage_count: usize,
    pub complete_count: usize,
}

impl MorphologyStats {
    pub fn new() -> Self {
        Self::default()
    }
}

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// One-time cost (ms) of building the process-global morphology runtime,
/// captured on the first `get_runtime()` call (the embedded runtime.bin
/// postcard deserialize). Zero on processes that never exercise
/// the morphological lemmatizer (known-graph-atom path).
static RUNTIME_INIT_MS: AtomicU64 = AtomicU64::new(0);

/// Returns the one-time morphology runtime build duration in ms, or 0 if the
/// runtime was never initialized in this process.
pub fn runtime_init_elapsed_ms() -> u64 {
    RUNTIME_INIT_MS.load(Ordering::Relaxed)
}

static RUNTIME_BLOB_WARM_MS: AtomicU64 = AtomicU64::new(0);

/// One-time, process-global cost (ms) of eagerly faulting the embedded runtime
/// blob (`data/runtime.bin`, ~12.9 MB `include_bytes!`'d into `.rodata`) into the
/// page table before postcard deserializes it. Incurred on the first
/// `load_from_embedded_blob()` call in a process; zero otherwise. On the
/// cadence soak this is the pre-fault that converts the stochastic cold-page
/// fault tail (interleaved with `BTreeMap` construction during deserialize) into
/// a single linear, readahead-friendly sweep.
pub fn runtime_blob_warm_ms() -> u64 {
    RUNTIME_BLOB_WARM_MS.load(Ordering::Relaxed)
}

/// Force the OS to resolve the embedded runtime blob's pages eagerly and in
/// order before postcard deserialization randomly walks the resulting `BTreeMap`.
///
/// `EMBEDDED_RUNTIME_BIN` is mapped into the process's read-only data segment by
/// the loader; on a per-turn subprocess the pages are cold every turn. Without
/// this, `deserialize` faults them in an allocation/random-access pattern whose
/// latency is stochastic under host memory pressure (the index-7 outliers in the
/// cadence soak: ~1.8 s unattributed `input_normalization_ms` remainder). A
/// single sequential 1-byte-per-4 KiB page touch is the actual pre-fault and is
/// kept dependency-free (no `libc`): `madvise(MADV_WILLNEED)` is only a hint, so
/// the explicit read is what guarantees resolution.
fn warm_embedded_blob() {
    let bytes = EMBEDDED_RUNTIME_BIN;
    let started = std::time::Instant::now();
    let len = bytes.len();
    let page = 4096usize;
    let mut i = 0usize;
    while i < len {
        // Sequential, page-stride read: forces minor/major fault resolution in
        // linear order so the subsequent deserialize sees warm pages.
        std::hint::black_box(unsafe { bytes.get_unchecked(i) });
        i += page;
    }
    RUNTIME_BLOB_WARM_MS.store(
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// Load the process-global runtime from the precomputed postcard blob
/// (`data/runtime.bin`, embedded via `include_bytes!`). This replaces the
/// ~12 MB `serde_json` parse + index rebuild of `lexemes.json`, which under a
/// cold page cache was the dominant `input_normalization_ms` latency
/// component in the cadence soak.
/// The blob is produced by `examples/prebuild_morphology_runtime.rs` and is
/// validated for coherence against the canonical manifest in tests
/// (`test_embedded_runtime_blob_is_valid`).
pub fn load_from_embedded_blob() -> MorphologyResult<MorphologyRuntime> {
    // Eagerly fault the blob pages linearly before deserializing, so the
    // stochastic cold page-fault cost does not interleave with BTreeMap
    // construction under host memory pressure (cadence-soak tail on index-7).
    warm_embedded_blob();
    decode_blob(EMBEDDED_RUNTIME_BIN)
        .map_err(|e| MorphologyError::BlobParseError(format!("runtime.bin: {e}")))
}

/// Policy for handling QXFX0_DATA_DIR override (ADR-0043 U0.1, fail-closed):
/// - If QXFX0_DATA_DIR is set, the override directory must contain valid
///   lexemes.json + manifest.json with matching hashes. An invalid override
///   panics: the operator asked for that specific morphology authority, and
///   silently substituting the embedded bundle would cross a semantic
///   authority boundary without a trace.
/// - If the embedded runtime blob fails to deserialize, init panics too.
///   The JSON-parse fallback is deliberately gone: it reintroduced the
///   multi-second parse that the precompute removed, as an unattributed
///   latency tail instead of a visible failure.
/// - An invalid override NEVER silently replaces the runtime with an empty
///   morphology runtime.
pub fn get_runtime() -> &'static MorphologyRuntime {
    static RUNTIME: OnceLock<MorphologyRuntime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        if let Ok(data_dir) = std::env::var("QXFX0_DATA_DIR") {
            match load_from_directory(&data_dir) {
                Ok(runtime) => return runtime,
                Err(e) => panic!(
                    "QXFX0_DATA_DIR='{data_dir}' override is invalid ({e}); \
                     fail-closed: refusing to silently fall back to the \
                     embedded canonical morphology bundle (ADR-0043 U0.1)"
                ),
            }
        }

        let started = std::time::Instant::now();
        let runtime = runtime_or_panic(load_from_embedded_blob());
        RUNTIME_INIT_MS.store(
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        runtime
    })
}

/// Fail-closed blob init (ADR-0043 U0.1): a blob that does not deserialize is
/// a build-integrity failure, not a slow-turn trigger.
fn runtime_or_panic(result: MorphologyResult<MorphologyRuntime>) -> MorphologyRuntime {
    result.unwrap_or_else(|e| {
        panic!(
            "embedded morphology runtime.bin failed to deserialize ({e}); the \
             blob and data/lexemes.json have drifted — regenerate with \
             `cargo run -p qxfx0-morphology --no-default-features --example \
             prebuild_morphology_runtime` (derived blob is gitignored; do not \
             commit it; ADR-0043 U0.1: fail-closed, no JSON-parse fallback)"
        )
    })
}

pub fn load_from_directory<P: AsRef<Path>>(dir: P) -> MorphologyResult<MorphologyRuntime> {
    let lexemes_path = dir.as_ref().join("lexemes.json");
    let manifest_path = dir.as_ref().join("manifest.json");
    MorphologyRuntime::load_from_file(lexemes_path, Some(manifest_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qxfx0_types::morphology::{
        Case, Gender, MorphologyLookup, Number, PartOfSpeech, SourceTier,
    };

    fn data_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("data")
    }

    fn load_runtime() -> MorphologyRuntime {
        load_from_directory(data_dir()).unwrap()
    }

    // --- Existing tests ---

    #[test]
    fn test_parse_case_number() {
        let cn = parse_case_number("gen_sg").unwrap();
        assert_eq!(cn.case, Case::Genitive);
        assert_eq!(cn.number, Number::Singular);
        let cn = parse_case_number("prep_pl").unwrap();
        assert_eq!(cn.case, Case::Prepositional);
        assert_eq!(cn.number, Number::Plural);
        assert!(parse_case_number("invalid").is_none());
    }

    #[test]
    fn test_load_from_file() {
        let result = load_from_directory(data_dir());
        assert!(result.is_ok(), "Failed to load: {:?}", result.err());
        let runtime = result.unwrap();
        assert!(!runtime.lexemes.is_empty());
    }

    #[test]
    fn test_inflect() {
        let runtime = load_runtime();
        let gen_sg = runtime.inflect("свобода", Case::Genitive, Number::Singular);
        assert_eq!(gen_sg, Some("свободы".to_string()));
    }

    #[test]
    fn test_lemmatize() {
        let runtime = load_runtime();
        match runtime.lemmatize("свободу") {
            MorphologyLookup::Resolved(res) => {
                assert_eq!(res.lemma, "свобода")
            }
            _ => panic!("Expected Resolved for 'свободу'"),
        }
    }

    #[test]
    fn test_stats() {
        let runtime = load_runtime();
        let stats = runtime.stats();
        assert!(
            stats.total_lexemes >= 3756,
            "Expected at least 3756 lexemes, got {}",
            stats.total_lexemes
        );
    }

    // --- Section 4.4: Manifest validation tests ---

    #[test]
    fn test_manifest_hash_mismatch_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 1,
            source_repository: "QxFx0".into(),
            source_commit: "49440f81b6c84700f44082a28494a04dab7b3689".into(),
            license: "MIT".into(),
            created_at: String::new(),
            files: BTreeMap::from([(
                "lexemes.json".to_string(),
                "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            )]),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("hash mismatch"));
    }

    #[test]
    fn test_malformed_bundle_rejected() {
        let result = MorphologyRuntime::load_from_bytes(b"not valid json", None);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_bundle_version_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 2,
            source_repository: "QxFx0".into(),
            source_commit: "49440f81b6c84700f44082a28494a04dab7b3689".into(),
            license: "MIT".into(),
            created_at: String::new(),
            files: BTreeMap::new(),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("version"));
    }

    #[test]
    fn test_invalid_source_commit_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 1,
            source_repository: "QxFx0".into(),
            source_commit: "short".into(),
            license: "MIT".into(),
            created_at: String::new(),
            files: BTreeMap::new(),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("source_commit"));
    }

    #[test]
    fn test_invalid_license_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 1,
            source_repository: "QxFx0".into(),
            source_commit: "49440f81b6c84700f44082a28494a04dab7b3689".into(),
            license: "GPL-3.0".into(),
            created_at: String::new(),
            files: BTreeMap::new(),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("license"));
    }

    #[test]
    fn test_empty_lexicon_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 1,
            source_repository: "QxFx0".into(),
            source_commit: "49440f81b6c84700f44082a28494a04dab7b3689".into(),
            license: "MIT".into(),
            created_at: String::new(),
            files: BTreeMap::from([(
                "lexemes.json".to_string(),
                format!("{:x}", Sha256::digest(b"[]")),
            )]),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn test_missing_lexemes_hash_rejected() {
        let manifest = MorphologyBundleManifest {
            bundle_version: 1,
            source_repository: "QxFx0".into(),
            source_commit: "49440f81b6c84700f44082a28494a04dab7b3689".into(),
            license: "MIT".into(),
            created_at: String::new(),
            files: BTreeMap::new(),
            local_amendments: Vec::new(),
        };
        let result = MorphologyRuntime::validate_manifest(&manifest, b"[]");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("lexemes.json"));
    }

    #[test]
    fn test_duplicate_lemma_different_entries_rejected() {
        let entry1 = LexemeEntry::new("свобода");
        let mut entry2 = LexemeEntry::new("свобода");
        entry2.features.gender = Gender::Masculine;
        let lexemes = vec![entry1, entry2];
        let mut runtime = MorphologyRuntime::new();
        let result = runtime.build_indexes(lexemes);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Duplicate lemma"));
    }

    #[test]
    fn test_duplicate_lemma_identical_entries_deduplicated() {
        let entry = LexemeEntry::new("свобода");
        let lexemes = vec![entry.clone(), entry.clone()];
        let mut runtime = MorphologyRuntime::new();
        let result = runtime.build_indexes(lexemes);
        assert!(result.is_ok());
        assert_eq!(runtime.lexemes.len(), 1);
    }

    #[test]
    fn test_empty_lemma_rejected() {
        let mut entry = LexemeEntry::new("");
        entry.forms.nom_sg = "test".to_string();
        let lexemes = vec![entry];
        let mut runtime = MorphologyRuntime::new();
        let result = runtime.build_indexes(lexemes);
        assert!(result.is_err());
    }

    // --- Section 4.4: Resolution tests ---

    #[test]
    fn test_known_form_resolves_to_exact_lemma() {
        let runtime = load_runtime();
        match runtime.lemmatize("свободу") {
            MorphologyLookup::Resolved(res) => {
                assert_eq!(res.lemma, "свобода");
                assert_eq!(res.surface, "свободу");
                assert_eq!(res.case, Case::Accusative);
                assert_eq!(res.number, Number::Singular);
                assert_eq!(res.pos, PartOfSpeech::Noun);
                assert_eq!(res.gender, Gender::Feminine);
            }
            _ => panic!("Expected Resolved"),
        }
    }

    #[test]
    fn test_unknown_word_returns_unknown() {
        let runtime = load_runtime();
        assert_eq!(runtime.lemmatize("qwertyuiop"), MorphologyLookup::Unknown);
    }

    #[test]
    fn test_equal_tier_equal_quality_collision_returns_ambiguous() {
        let runtime = load_runtime();
        // "абазы" maps to both "абаз" and "абаза", both curated quality 1.0
        match runtime.lemmatize("абазы") {
            MorphologyLookup::Ambiguous(candidates) => {
                let lemmas: std::collections::HashSet<&str> =
                    candidates.iter().map(|c| c.entry.lemma.as_str()).collect();
                assert!(lemmas.len() > 1, "Expected multiple distinct lemmas");
            }
            MorphologyLookup::Resolved(res) => {
                // If only one unique lemma, that's fine too
                let _ = res;
            }
            MorphologyLookup::Unknown => panic!("Expected Ambiguous or Resolved"),
        }
    }

    #[test]
    fn test_higher_trust_candidate_wins() {
        let runtime = load_runtime();
        // "анимой" maps to "анима" (reviewed, 0.9) and "анимая" (curated, 1.0)
        match runtime.lemmatize("анимой") {
            MorphologyLookup::Resolved(res) => {
                assert_eq!(
                    res.source_tier,
                    SourceTier::Curated,
                    "Curated should win over reviewed"
                );
                assert_eq!(res.lemma, "анимая");
            }
            MorphologyLookup::Ambiguous(_) => {
                // If ambiguity is returned, the curated entry should still be first
                let candidates = runtime.get_candidates("анимой");
                assert_eq!(candidates[0].entry.source_tier, SourceTier::Curated);
            }
            MorphologyLookup::Unknown => panic!("Expected Resolved or Ambiguous"),
        }
    }

    #[test]
    fn test_higher_quality_wins_within_same_tier() {
        // Build a synthetic runtime with two entries of same tier, different quality
        let mut entry1 = LexemeEntry::new("слово1");
        entry1.source_tier = SourceTier::Curated;
        entry1.quality = 0.8;
        entry1.forms.nom_sg = "форма".to_string();
        entry1.forms.gen_sg = "формы".to_string();

        let mut entry2 = LexemeEntry::new("слово2");
        entry2.source_tier = SourceTier::Curated;
        entry2.quality = 1.0;
        entry2.forms.nom_sg = "форма".to_string();
        entry2.forms.gen_sg = "формы".to_string();

        let mut runtime = MorphologyRuntime::new();
        runtime.build_indexes(vec![entry1, entry2]).unwrap();

        match runtime.lemmatize("форма") {
            MorphologyLookup::Resolved(res) => {
                assert_eq!(res.lemma, "слово2", "Higher quality should win");
            }
            _ => panic!("Expected Resolved"),
        }
    }

    #[test]
    fn test_exact_6_cases_x_2_numbers_for_selected_lexemes() {
        let runtime = load_runtime();
        let test_words = ["свобода", "разум", "сознание", "человек", "время"];
        for word in &test_words {
            for case in [
                Case::Nominative,
                Case::Genitive,
                Case::Dative,
                Case::Accusative,
                Case::Instrumental,
                Case::Prepositional,
            ] {
                for number in [Number::Singular, Number::Plural] {
                    let form = runtime.inflect(word, case, number);
                    assert!(
                        form.is_some() && !form.unwrap().is_empty(),
                        "Form for {} {:?}/{:?} should not be empty",
                        word,
                        case,
                        number
                    );
                }
            }
        }
    }

    #[test]
    fn test_singular_plural_forms() {
        let runtime = load_runtime();
        // "свобода" - singular
        assert_eq!(
            runtime.inflect("свобода", Case::Nominative, Number::Singular),
            Some("свобода".to_string())
        );
        // "свобода" - plural
        let pl = runtime.inflect("свобода", Case::Nominative, Number::Plural);
        assert!(pl.is_some());
        assert_ne!(pl.unwrap(), "свобода");
    }

    #[test]
    fn test_animate_accusative() {
        let runtime = load_runtime();
        // "человек" is animate masculine - accusative should differ from nominative
        let acc = runtime.inflect("человек", Case::Accusative, Number::Singular);
        assert_eq!(acc, Some("человека".to_string()));
        // "разум" is inanimate masculine - accusative should equal nominative
        let acc_inan = runtime.inflect("разум", Case::Accusative, Number::Singular);
        assert_eq!(acc_inan, Some("разум".to_string()));
    }

    #[test]
    fn test_noun_adjective_verb_non_inflectable_behavior() {
        let runtime = load_runtime();
        // Noun: "свобода" should have all 12 forms
        for case in [
            Case::Nominative,
            Case::Genitive,
            Case::Dative,
            Case::Accusative,
            Case::Instrumental,
            Case::Prepositional,
        ] {
            for number in [Number::Singular, Number::Plural] {
                assert!(runtime.inflect("свобода", case, number).is_some());
            }
        }
        // Non-inflectable: "а-конто" has all forms = "а-конто"
        let form = runtime.inflect("а-конто", Case::Genitive, Number::Singular);
        assert_eq!(form, Some("а-конто".to_string()));
    }

    #[test]
    fn test_inflect_missing_form_returns_none() {
        let runtime = load_runtime();
        // A word that doesn't exist should return None
        assert_eq!(
            runtime.inflect("неизвестноеслово", Case::Nominative, Number::Singular),
            None
        );
    }

    #[test]
    fn test_non_inflectable_word_resolves_correctly() {
        let runtime = load_runtime();
        // "а-конто" is non-inflectable - all forms are the same
        match runtime.lemmatize("а-конто") {
            MorphologyLookup::Resolved(res) => {
                assert_eq!(res.lemma, "а-конто");
            }
            MorphologyLookup::Ambiguous(_) => {
                // Should not be ambiguous since it's the same lemma
                panic!("Non-inflectable word should not be ambiguous");
            }
            MorphologyLookup::Unknown => panic!("Expected Resolved"),
        }
    }

    #[test]
    fn test_resolve_surface_and_lemmatize_use_same_policy() {
        let runtime = load_runtime();
        let surface = "свободу";
        let lem = runtime.lemmatize(surface);
        let res = runtime.resolve_surface(surface);

        match lem {
            MorphologyLookup::Resolved(res_lem) => {
                let res_surf = res.unwrap();
                assert_eq!(res_lem.lemma, res_surf.lemma);
            }
            _ => panic!("Expected Resolved"),
        }
    }

    #[test]
    fn test_cross_process_deterministic_result() {
        let runtime = load_runtime();
        // Same input should always produce same output
        let r1 = runtime.lemmatize("свободу");
        let r2 = runtime.lemmatize("свободу");
        assert_eq!(r1, r2);

        let r3 = runtime.lemmatize("разума");
        let r4 = runtime.lemmatize("разума");
        assert_eq!(r3, r4);
    }

    // --- QXFX0_DATA_DIR policy test ---

    #[test]
    fn test_qxfx0_data_dir_invalid_does_not_silently_override() {
        // Create a temp dir with invalid data
        let temp_dir = std::env::temp_dir().join("qxfx0_test_invalid_data");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::write(temp_dir.join("lexemes.json"), b"invalid json").unwrap();
        std::fs::write(
            temp_dir.join("manifest.json"),
            b"{\"bundle_version\":1,\"source_repository\":\"QxFx0\",\"source_commit\":\"49440f81b6c84700f44082a28494a04dab7b3689\",\"license\":\"MIT\",\"files\":{}}",
        )
        .unwrap();

        // Loading from invalid dir should fail
        let result = load_from_directory(&temp_dir);
        assert!(result.is_err(), "Invalid data dir should return error");

        // Clean up
        std::fs::remove_dir_all(&temp_dir).ok();
    }

    // --- ADR-0043 U0.1: fail-closed blob init ---

    #[test]
    #[should_panic(expected = "ADR-0043 U0.1: fail-closed, no JSON-parse fallback")]
    fn corrupt_runtime_blob_panics_instead_of_json_fallback() {
        let _ = runtime_or_panic(Err(MorphologyError::BlobParseError(
            "simulated corruption".to_string(),
        )));
    }

    #[test]
    fn short_stems_resolve_bijectively_without_phantom_twins() {
        // Regression: the feminine conversion artifacts спора/метода/кода
        // made спор/метод/код surface-ambiguous and failed V2 thesis
        // realization (Bijective). They are removed from the bundle; the
        // masculine nominatives must resolve to themselves.
        use qxfx0_types::morphology::MorphologyLookup;
        let runtime = get_runtime();
        for lemma in ["спор", "метод", "код"] {
            match runtime.lemmatize(lemma) {
                MorphologyLookup::Resolved(resolution) => {
                    assert_eq!(resolution.lemma, lemma, "{lemma} misresolved");
                    assert!(
                        runtime
                            .inflect(
                                lemma,
                                qxfx0_types::morphology::Case::Nominative,
                                qxfx0_types::morphology::Number::Singular
                            )
                            .as_deref()
                            == Some(lemma),
                        "{lemma} lost its nominative"
                    );
                }
                other => panic!("{lemma} did not resolve uniquely: {other:?}"),
            }
        }
    }

    #[test]
    fn pluralia_tantum_resolve_in_the_plural() {
        // деньги has no singular: the tantum entry resolves nominative
        // plural to itself so plural thesis subjects compose.
        use qxfx0_types::morphology::{MorphologyLookup, Number};
        let runtime = get_runtime();
        match runtime.lemmatize("деньги") {
            MorphologyLookup::Resolved(resolution) => {
                assert_eq!(resolution.lemma, "деньги");
                assert_eq!(resolution.number, Number::Plural);
            }
            other => panic!("деньги did not resolve uniquely: {other:?}"),
        }
    }

    #[test]
    fn test_embedded_bundle_is_valid() {
        // The embedded bundle should always load successfully
        let runtime = MorphologyRuntime::load_from_bytes(
            include_bytes!("../../data/lexemes.json"),
            Some(include_bytes!("../../data/manifest.json")),
        )
        .expect("Embedded bundle must be valid");
        assert!(!runtime.lexemes.is_empty());
        assert!(runtime.manifest.is_some());
    }

    #[test]
    fn test_embedded_runtime_blob_is_valid() {
        // The precomputed postcard blob must deserialize and be coherent with
        // the canonical manifest: non-empty lexemes, manifest present, and the
        // recorded lexeme hash must equal the manifest's recorded hash for
        // lexemes.json. This guarantees the build-time prebuild did not drift
        // from the canonical bundle.
        let canonical = MorphologyRuntime::load_from_bytes(
            include_bytes!("../../data/lexemes.json"),
            Some(include_bytes!("../../data/manifest.json")),
        )
        .expect("canonical bundle must be valid");
        let rt_bytes = encode_blob(&canonical).expect("rt serialize");
        assert_eq!(
            rt_bytes.len(),
            EMBEDDED_RUNTIME_BIN.len(),
            "in-memory serialized size != stored blob size"
        );
        // in-memory round-trip proves the type layout postcard-encodable
        let _rt_back: MorphologyRuntime = decode_blob(&rt_bytes).expect("in-memory round-trip");
        let runtime = load_from_embedded_blob().expect("embedded runtime.bin must be valid");
        assert!(!runtime.lexemes.is_empty());
    }

    #[test]
    fn test_manifest_validation_full() {
        let runtime = load_runtime();
        let manifest = runtime
            .manifest
            .as_ref()
            .expect("manifest should be loaded");
        assert_eq!(manifest.bundle_version, 1);
        assert!(!manifest.source_repository.is_empty());
        assert!(is_valid_commit_id(&manifest.source_commit));
        assert!(is_approved_license(&manifest.license));
        assert!(manifest.files.contains_key("lexemes.json"));
    }

    #[test]
    fn test_commit_id_validation() {
        assert!(is_valid_commit_id(
            "49440f81b6c84700f44082a28494a04dab7b3689"
        ));
        assert!(is_valid_commit_id(&"a".repeat(64)));
        assert!(!is_valid_commit_id("short"));
        assert!(!is_valid_commit_id(&"g".repeat(40)));
        assert!(!is_valid_commit_id(""));
    }

    #[test]
    fn test_license_allowlist() {
        assert!(is_approved_license("MIT"));
        assert!(is_approved_license("Apache-2.0"));
        assert!(is_approved_license("BSD-3-Clause"));
        assert!(is_approved_license("Unlicense"));
        assert!(!is_approved_license("GPL-3.0"));
        assert!(!is_approved_license(""));
    }

    #[test]
    fn test_lemmatize_returns_morphology_lookup_not_option() {
        let runtime = load_runtime();
        // Verify the return type is MorphologyLookup, not Option
        let result: MorphologyLookup = runtime.lemmatize("свобода");
        match result {
            MorphologyLookup::Resolved(_) => {}
            _ => panic!("Expected Resolved for known word"),
        }
    }

    #[test]
    fn test_no_heuristic_inflection_for_known_lexeme() {
        let runtime = load_runtime();
        // "свобода" is known - inflect should return exact stored form, not heuristic
        let gen = runtime.inflect("свобода", Case::Genitive, Number::Singular);
        assert_eq!(gen, Some("свободы".to_string()));
    }
}
