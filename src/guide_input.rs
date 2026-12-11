//! Shared guide-path classification and non-following opening.
//!
//! This binary-private module is the single implementation shared by every
//! CLI and internal guide-reading route. It is not a downstream Rust API.

#[cfg(unix)]
use crate::path_codec::render_raw_bytes;
#[cfg(windows)]
use crate::path_codec::render_wide_units;
use crate::path_codec::{contains_display_unsafe, render_utf8_component};
use crate::proven::anchor::{
    anchor_resolution_plan, beneath_plan, classify_tail, parent_reduction_outcome,
    parent_reduction_plan, AnchorResolution, AnchorStep, BeneathPlan, BeneathStep, ComponentKind,
    ParentOutcome, ReductionStep, TailClass,
};
pub(crate) use crate::proven::authority::GuideAuthority;
use crate::proven::authority::{
    classify_entry, directory_entry_verdict, guide_route, walk_entry_verdict, CandidatePlace,
    EntryClass, EntryFacts, GuideRoute, WalkVerdict,
};
use crate::proven::windows_names::{implicit_name_shape, ImplicitNameShape};
use std::error::Error;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const MAX_DIAGNOSTIC_CHARS: usize = 320;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateClass<'a> {
    ProvenInAnchor(&'a Path),
    ProvenExternal,
    ParentContaining(&'a Path),
}

impl<'a> CandidateClass<'a> {
    /// The verified authority kernel's view of this classification.
    fn place(self) -> CandidatePlace<&'a Path> {
        match self {
            Self::ProvenInAnchor(tail) => CandidatePlace::InAnchor(tail),
            Self::ProvenExternal => CandidatePlace::External,
            Self::ParentContaining(tail) => CandidatePlace::ParentContaining(tail),
        }
    }
}

#[derive(Debug)]
pub(crate) enum GuideInputError {
    InvalidName {
        name: String,
        reason: &'static str,
    },
    InvalidPath {
        path: PathBuf,
        reason: &'static str,
    },
    InvalidAnchor {
        path: PathBuf,
        reason: &'static str,
    },
    UnsafePath {
        path: PathBuf,
        reason: &'static str,
    },
    Io {
        path: PathBuf,
        operation: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for GuideInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName { name, reason } => write!(
                formatter,
                "invalid implicit guide name {}: {reason}",
                render_bounded_text(name, true)
            ),
            Self::InvalidPath { path, reason } => write!(
                formatter,
                "invalid explicit guide path {}: {reason}",
                render_path(path)
            ),
            Self::InvalidAnchor { path, reason } => write!(
                formatter,
                "invalid guide trust anchor {}: {reason}",
                render_path(path)
            ),
            Self::UnsafePath { path, reason } => {
                write!(
                    formatter,
                    "unsafe guide path {}: {reason}",
                    render_path(path)
                )
            }
            Self::Io {
                path,
                operation,
                source,
            } => write!(
                formatter,
                "could not {operation} guide path {} ({:?})",
                render_path(path),
                source.kind()
            ),
        }
    }
}

impl Error for GuideInputError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GuideAnchor {
    current_dir: PathBuf,
    spelling: PathBuf,
    canonical: PathBuf,
}

impl GuideAnchor {
    pub(crate) fn new(path: &Path) -> Result<Self, GuideInputError> {
        let current_dir = std::env::current_dir().map_err(|source| GuideInputError::Io {
            path: PathBuf::from("."),
            operation: "resolve the current directory for",
            source,
        })?;
        let spelling = lexical_absolute(path, &current_dir, path)?;
        let canonical =
            canonicalize_anchor_preserving_parent_order(&spelling).map_err(|source| {
                GuideInputError::Io {
                    path: path.to_path_buf(),
                    operation: "resolve the trust anchor for",
                    source,
                }
            })?;
        let metadata = fs::metadata(&canonical).map_err(|source| GuideInputError::Io {
            path: path.to_path_buf(),
            operation: "inspect the trust anchor for",
            source,
        })?;
        if !metadata.is_dir() {
            return Err(GuideInputError::InvalidAnchor {
                path: path.to_path_buf(),
                reason: "the selected anchor is not a directory",
            });
        }

        Ok(Self {
            current_dir,
            spelling,
            canonical,
        })
    }

    pub(crate) fn validate_implicit(
        &self,
        path: &Path,
        logical_path: &Path,
    ) -> Result<(), GuideInputError> {
        let candidate = lexical_absolute(path, &self.current_dir, path)?;
        let place = classify_candidate(&self.spelling, &candidate).place();
        match guide_route(GuideAuthority::Implicit, place) {
            GuideRoute::WalkBeneath {
                tail,
                exact_implicit_entry,
            } => self
                .walk_beneath(&candidate, tail, exact_implicit_entry, logical_path)
                .map(|_| ()),
            // `theorem_implicit_authority_stays_beneath`: implicit authority
            // never selects the external or parent-reduction route.
            GuideRoute::CheckExternalEntry
            | GuideRoute::ReduceParents(_)
            | GuideRoute::RejectImplicitEscape => Err(implicit_escape(logical_path)),
        }
    }

    pub(crate) fn read(
        &self,
        path: &Path,
        logical_path: &Path,
        authority: GuideAuthority,
    ) -> Result<String, GuideInputError> {
        // Validate every concrete path before entry access. CLI inputs and
        // manually constructed internal GuideLocations are also prevalidated
        // before anchor construction; this remains defense in depth.
        validate_explicit_path(path)?;

        let candidate = lexical_absolute(path, &self.current_dir, path)?;
        // The verified `proven::authority::guide_route` decides the
        // validation from the authority and the candidate's place; this glue
        // performs the I/O that route names.
        let place = classify_candidate(&self.spelling, &candidate).place();
        let (access_path, metadata) = match guide_route(authority, place) {
            GuideRoute::WalkBeneath {
                tail,
                exact_implicit_entry,
            } => {
                let metadata =
                    self.walk_beneath(&candidate, tail, exact_implicit_entry, logical_path)?;
                (candidate.clone(), metadata)
            }
            GuideRoute::CheckExternalEntry => {
                let metadata = validate_final_entry(&candidate, logical_path)?;
                (candidate.clone(), metadata)
            }
            GuideRoute::ReduceParents(tail) => {
                self.validate_parent_containing(&candidate, tail, logical_path)?
            }
            GuideRoute::RejectImplicitEscape => return Err(implicit_escape(logical_path)),
        };

        open_and_read(&access_path, logical_path, &metadata)
    }

    /// The `WalkBeneath` route: walk the in-anchor tail and then, when the
    /// route asks for it, require an exactly matching implicit entry.
    fn walk_beneath(
        &self,
        candidate: &Path,
        tail: &Path,
        exact_implicit_entry: bool,
        logical_path: &Path,
    ) -> Result<Metadata, GuideInputError> {
        let metadata = self.validate_beneath(candidate, tail, logical_path)?;
        if exact_implicit_entry {
            validate_exact_implicit_entry(candidate, logical_path)?;
        }
        Ok(metadata)
    }

    fn validate_beneath(
        &self,
        candidate: &Path,
        tail: &Path,
        logical_path: &Path,
    ) -> Result<Metadata, GuideInputError> {
        self.validate_beneath_from(&self.spelling, candidate, tail, logical_path)
    }

    /// Reduce a parent-containing explicit tail from the canonical anchor.
    ///
    /// The verified `proven::anchor::parent_reduction_plan` decides one step
    /// per component; this glue performs exactly the I/O each step names, in
    /// plan order. While a component remains uncancelled, `current` names
    /// the most recent one, so a `..` that erases it inspects exactly that
    /// component first.
    fn validate_parent_containing(
        &self,
        candidate: &Path,
        tail: &Path,
        logical_path: &Path,
    ) -> Result<(PathBuf, Metadata), GuideInputError> {
        let components: Vec<Component<'_>> = tail.components().collect();
        let plan = parent_reduction_plan(&component_kinds(&components));
        let mut current = self.canonical.clone();

        for (step, component) in plan.steps.iter().zip(&components) {
            match step {
                ReductionStep::Descend => current.push(component.as_os_str()),
                ReductionStep::Stay => {}
                ReductionStep::InspectThenAscend => {
                    validate_component_before_parent(&current, logical_path)?;
                    current.pop();
                }
                ReductionStep::AscendAboveAnchor => {
                    current.pop();
                }
                ReductionStep::RejectRootOrPrefix => {
                    return Err(GuideInputError::UnsafePath {
                        path: logical_path.to_path_buf(),
                        reason: "a parent-containing guide path has an ambiguous root or prefix",
                    });
                }
            }
        }

        match parent_reduction_outcome(current.starts_with(&self.canonical), plan.left_anchor) {
            ParentOutcome::LeavesAndReturns => Err(GuideInputError::UnsafePath {
                path: logical_path.to_path_buf(),
                reason:
                    "a parent-containing guide path leaves and then returns to its trust anchor",
            }),
            ParentOutcome::InAnchor => {
                let normalized_tail = current.strip_prefix(&self.canonical).map_err(|_| {
                    GuideInputError::UnsafePath {
                        path: logical_path.to_path_buf(),
                        reason: "a parent-containing guide path could not be proven in-anchor",
                    }
                })?;
                let metadata = self.validate_beneath_from(
                    &self.canonical,
                    &current,
                    normalized_tail,
                    logical_path,
                )?;
                Ok((current, metadata))
            }
            ParentOutcome::External => {
                let metadata = validate_final_entry(candidate, logical_path)?;
                Ok((candidate.to_path_buf(), metadata))
            }
        }
    }

    fn validate_beneath_from(
        &self,
        anchor: &Path,
        candidate: &Path,
        tail: &Path,
        logical_path: &Path,
    ) -> Result<Metadata, GuideInputError> {
        // The verified `proven::anchor::beneath_plan` decides one step per
        // component; this glue performs the I/O each step names, in order.
        let components: Vec<Component<'_>> = tail.components().collect();
        let steps = match beneath_plan(&component_kinds(&components)) {
            BeneathPlan::NamesAnchor => {
                return Err(GuideInputError::UnsafePath {
                    path: logical_path.to_path_buf(),
                    reason: "the selected guide path names the trust anchor, not a regular file",
                });
            }
            BeneathPlan::Walk(steps) => steps,
        };

        let mut current = anchor.to_path_buf();
        for (step, component) in steps.iter().zip(&components) {
            let final_entry = match step {
                BeneathStep::RejectUnresolved => {
                    return Err(GuideInputError::UnsafePath {
                        path: logical_path.to_path_buf(),
                        reason: "the guide path has an unresolved parent, root, or prefix below its trust anchor",
                    });
                }
                BeneathStep::InspectAncestor => false,
                BeneathStep::InspectFinal => true,
            };
            current.push(component.as_os_str());
            let metadata =
                fs::symlink_metadata(&current).map_err(|source| GuideInputError::Io {
                    path: logical_path.to_path_buf(),
                    operation: "inspect",
                    source,
                })?;
            // The verified `proven::authority::walk_entry_verdict` decides
            // the step from the no-follow metadata.
            match walk_entry_verdict(final_entry, entry_facts(&metadata)) {
                WalkVerdict::Continue => {}
                WalkVerdict::LinkLike => {
                    return Err(GuideInputError::UnsafePath {
                        path: logical_path.to_path_buf(),
                        reason: if final_entry {
                            "the final guide entry is a link or reparse point"
                        } else {
                            "a guide-path ancestor below the trust anchor is a link or reparse point"
                        },
                    });
                }
                WalkVerdict::NotDirectory => {
                    return Err(GuideInputError::UnsafePath {
                        path: logical_path.to_path_buf(),
                        reason: "a guide-path ancestor below the trust anchor is not a directory",
                    });
                }
            }
        }

        let metadata = validate_final_entry(candidate, logical_path)?;
        let canonical_candidate =
            fs::canonicalize(candidate).map_err(|source| GuideInputError::Io {
                path: logical_path.to_path_buf(),
                operation: "resolve",
                source,
            })?;
        if !canonical_candidate.starts_with(&self.canonical) {
            return Err(GuideInputError::UnsafePath {
                path: logical_path.to_path_buf(),
                reason: "the guide resolves outside its canonical trust anchor",
            });
        }
        Ok(metadata)
    }
}

pub(crate) fn validate_implicit_name(name: &str) -> Result<(), GuideInputError> {
    match implicit_name_shape(name) {
        ImplicitNameShape::Empty => {
            return Err(GuideInputError::InvalidName {
                name: name.to_string(),
                reason: "the name must contain exactly one nonempty filename component",
            });
        }
        ImplicitNameShape::ContainsSeparator => {
            return Err(GuideInputError::InvalidName {
                name: name.to_string(),
                reason: "directory separators are not allowed",
            });
        }
        ImplicitNameShape::Candidate => {}
    }

    let path = Path::new(name);
    let mut components = path.components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(GuideInputError::InvalidName {
            name: name.to_string(),
            reason: "the name must be one ordinary relative filename component",
        });
    }

    #[cfg(windows)]
    validate_windows_component(path, path.as_os_str(), false)?;

    Ok(())
}

pub(crate) fn is_link_like(metadata: &Metadata) -> bool {
    platform_is_link_like(metadata)
}

/// The no-follow facts the verified entry checks decide from.
fn entry_facts(metadata: &Metadata) -> EntryFacts {
    EntryFacts {
        link_like: is_link_like(metadata),
        is_dir: metadata.is_dir(),
        is_file: metadata.is_file(),
    }
}

fn implicit_escape(logical_path: &Path) -> GuideInputError {
    GuideInputError::UnsafePath {
        path: logical_path.to_path_buf(),
        reason: "an implicit guide must remain beneath its trust anchor",
    }
}

/// Render a path for a diagnostic, as the contract's diagnostic rules
/// require: as written when it is UTF-8 without a display-unsafe scalar (a
/// C0, DEL, or C1 control, or an invisible scalar), and otherwise in the
/// reversible, double-quoted form of the verified `path_codec` renderers,
/// which escape every display-unsafe scalar and every non-UTF-8 byte or
/// ill-formed UTF-16 code unit. The whole path selects the
/// form. At most `MAX_DIAGNOSTIC_CHARS` scalars, bytes, or code units are
/// shown; a cut path ends with `…`, after the reversible form's closing quote.
pub(crate) fn render_path(path: &Path) -> String {
    let value = path.as_os_str();
    if let Some(text) = value.to_str() {
        return render_bounded_text(text, contains_display_unsafe(text));
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let bytes = value.as_bytes();
        let shown = bytes.len().min(MAX_DIAGNOSTIC_CHARS);
        mark_cut(render_raw_bytes(&bytes[..shown]), shown < bytes.len())
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let units: Vec<u16> = value.encode_wide().take(MAX_DIAGNOSTIC_CHARS + 1).collect();
        let shown = units.len().min(MAX_DIAGNOSTIC_CHARS);
        mark_cut(render_wide_units(&units[..shown]), shown < units.len())
    }
}

/// Show at most `MAX_DIAGNOSTIC_CHARS` scalars of `text`: as written, or in
/// the reversible double-quoted form when `reversible` is set.
fn render_bounded_text(text: &str, reversible: bool) -> String {
    let shown_end = text
        .char_indices()
        .nth(MAX_DIAGNOSTIC_CHARS)
        .map_or(text.len(), |(index, _)| index);
    let shown = &text[..shown_end];
    let rendered = if reversible {
        render_utf8_component(shown)
    } else {
        shown.to_owned()
    };
    mark_cut(rendered, shown_end < text.len())
}

fn mark_cut(rendered: String, cut: bool) -> String {
    if cut {
        format!("{rendered}…")
    } else {
        rendered
    }
}

pub(crate) fn validate_explicit_path(path: &Path) -> Result<(), GuideInputError> {
    validate_explicit_path_spelling(path)
}

/// Classify a candidate against the complete anchor spelling: a
/// component-wise prefix (`Path::strip_prefix`) leaves a tail that the
/// verified `proven::anchor::classify_tail` classifies.
fn classify_candidate<'a>(anchor: &Path, candidate: &'a Path) -> CandidateClass<'a> {
    let Ok(tail) = candidate.strip_prefix(anchor) else {
        return CandidateClass::ProvenExternal;
    };
    let components: Vec<Component<'_>> = tail.components().collect();
    match classify_tail(&component_kinds(&components)) {
        TailClass::ParentContaining => CandidateClass::ParentContaining(tail),
        TailClass::InAnchor => CandidateClass::ProvenInAnchor(tail),
    }
}

/// The kind of each host path component, as the verified anchor kernels
/// see it.
fn component_kinds(components: &[Component<'_>]) -> Vec<ComponentKind> {
    components
        .iter()
        .map(|component| match component {
            Component::Prefix(_) => ComponentKind::Prefix,
            Component::RootDir => ComponentKind::RootDir,
            Component::CurDir => ComponentKind::CurDir,
            Component::ParentDir => ComponentKind::ParentDir,
            Component::Normal(_) => ComponentKind::Normal,
        })
        .collect()
}

fn validate_component_before_parent(
    path: &Path,
    logical_path: &Path,
) -> Result<(), GuideInputError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "inspect the component before '..' in",
        source,
    })?;
    match directory_entry_verdict(entry_facts(&metadata)) {
        WalkVerdict::Continue => Ok(()),
        WalkVerdict::LinkLike => Err(GuideInputError::UnsafePath {
            path: logical_path.to_path_buf(),
            reason: "a parent-containing guide path crosses a link or reparse point before '..'",
        }),
        WalkVerdict::NotDirectory => Err(GuideInputError::UnsafePath {
            path: logical_path.to_path_buf(),
            reason: "a guide-path component before '..' is not a directory",
        }),
    }
}

pub(crate) fn canonicalize_anchor_preserving_parent_order(path: &Path) -> io::Result<PathBuf> {
    let components: Vec<Component<'_>> = path.components().collect();
    let (from_current_dir, steps) = match anchor_resolution_plan(&component_kinds(&components)) {
        AnchorResolution::Direct => return fs::canonicalize(path),
        AnchorResolution::Stepwise {
            from_current_dir,
            steps,
        } => (from_current_dir, steps),
    };

    // Resolve every spelling prefix before applying its following parent.
    // Windows would otherwise erase `alias/..` before observing the reparse
    // alias, unlike Unix path traversal and the v0.2 anchor contract. The
    // verified `proven::anchor::anchor_resolution_plan` orders the steps.
    let mut pending = if from_current_dir {
        std::env::current_dir()?
    } else {
        PathBuf::new()
    };
    for (step, component) in steps.iter().zip(&components) {
        match step {
            AnchorStep::ResolveThenAscend => {
                let resolved_prefix = fs::canonicalize(&pending)?;
                if !fs::metadata(&resolved_prefix)?.is_dir() {
                    return Err(io::Error::other(
                        "an anchor component before '..' is not a directory",
                    ));
                }
                pending = resolved_prefix;
                pending.pop();
            }
            AnchorStep::Skip => {}
            AnchorStep::Append => pending.push(component.as_os_str()),
        }
    }

    fs::canonicalize(pending)
}

fn validate_final_entry(path: &Path, logical_path: &Path) -> Result<Metadata, GuideInputError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "inspect",
        source,
    })?;
    let reason = match classify_entry(entry_facts(&metadata)) {
        EntryClass::RegularFile => return Ok(metadata),
        EntryClass::LinkLike => "the final guide entry is a link or reparse point",
        EntryClass::Directory => "the selected guide entry is a directory",
        EntryClass::Other => "the selected guide entry is not a regular file",
    };
    Err(GuideInputError::UnsafePath {
        path: logical_path.to_path_buf(),
        reason,
    })
}

#[cfg(windows)]
fn validate_exact_implicit_entry(path: &Path, logical_path: &Path) -> Result<(), GuideInputError> {
    let parent = path.parent().ok_or_else(|| GuideInputError::UnsafePath {
        path: logical_path.to_path_buf(),
        reason: "the implicit guide has no containing directory",
    })?;
    let expected_name = path
        .file_name()
        .ok_or_else(|| GuideInputError::UnsafePath {
            path: logical_path.to_path_buf(),
            reason: "the implicit guide has no filename component",
        })?;
    let entries = fs::read_dir(parent).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "enumerate the containing directory for",
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| GuideInputError::Io {
            path: logical_path.to_path_buf(),
            operation: "enumerate the containing directory for",
            source,
        })?;
        if entry.file_name() == expected_name {
            return Ok(());
        }
    }

    Err(GuideInputError::UnsafePath {
        path: logical_path.to_path_buf(),
        reason: "the implicit name did not exactly match an enumerated directory entry",
    })
}

#[cfg(not(windows))]
fn validate_exact_implicit_entry(
    _path: &Path,
    _logical_path: &Path,
) -> Result<(), GuideInputError> {
    Ok(())
}

fn open_and_read(
    path: &Path,
    logical_path: &Path,
    path_metadata: &Metadata,
) -> Result<String, GuideInputError> {
    let path_identity =
        path_identity(path, path_metadata).map_err(|source| GuideInputError::Io {
            path: logical_path.to_path_buf(),
            operation: "record the identity of",
            source,
        })?;

    let mut options = OpenOptions::new();
    options.read(true);
    configure_nonfollowing_open(&mut options);
    let mut file = options.open(path).map_err(|source| {
        if is_no_follow_error(&source) {
            GuideInputError::UnsafePath {
                path: logical_path.to_path_buf(),
                reason: "the final guide entry became a link or reparse point",
            }
        } else {
            GuideInputError::Io {
                path: logical_path.to_path_buf(),
                operation: "open",
                source,
            }
        }
    })?;

    validate_regular_handle(&file).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "validate the opened handle for",
        source,
    })?;
    let opened_identity = handle_identity(&file).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "record the opened identity of",
        source,
    })?;
    if path_identity != opened_identity {
        return Err(GuideInputError::UnsafePath {
            path: logical_path.to_path_buf(),
            reason: "the guide entry identity changed while it was being opened",
        });
    }

    let mut content = String::new();
    file.read_to_string(&mut content)
        .map_err(|source| GuideInputError::Io {
            path: logical_path.to_path_buf(),
            operation: "read",
            source,
        })?;
    validate_regular_handle(&file).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "revalidate the opened handle for",
        source,
    })?;
    let completed_identity = handle_identity(&file).map_err(|source| GuideInputError::Io {
        path: logical_path.to_path_buf(),
        operation: "revalidate the opened identity of",
        source,
    })?;
    if completed_identity != opened_identity {
        return Err(GuideInputError::UnsafePath {
            path: logical_path.to_path_buf(),
            reason: "the opened guide identity changed while it was being read",
        });
    }
    Ok(content)
}

fn lexical_absolute(
    path: &Path,
    current_dir: &Path,
    logical_path: &Path,
) -> Result<PathBuf, GuideInputError> {
    #[cfg(not(windows))]
    let _ = logical_path;

    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }

    #[cfg(windows)]
    {
        use std::path::Prefix;

        match path.components().next() {
            Some(Component::Prefix(component)) => match component.kind() {
                Prefix::Disk(_) => {
                    return Err(GuideInputError::InvalidPath {
                        path: logical_path.to_path_buf(),
                        reason: "drive-relative guide paths are not supported",
                    });
                }
                _ => {
                    return Err(GuideInputError::InvalidPath {
                        path: logical_path.to_path_buf(),
                        reason: "the guide path uses an unsupported Windows prefix",
                    });
                }
            },
            Some(Component::RootDir) => {
                return Err(GuideInputError::InvalidPath {
                    path: logical_path.to_path_buf(),
                    reason: "current-drive-root-relative guide paths are not supported",
                });
            }
            _ => {}
        }
    }

    Ok(current_dir.join(path))
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
fn path_identity(_path: &Path, metadata: &Metadata) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;

    Ok(FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(unix)]
fn handle_identity(file: &File) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    Ok(FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(unix)]
fn validate_regular_handle(file: &File) -> io::Result<()> {
    if file.metadata()?.file_type().is_file() {
        Ok(())
    } else {
        Err(io::Error::other(
            "the opened guide handle is not a regular file",
        ))
    }
}

#[cfg(unix)]
fn configure_nonfollowing_open(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(libc::O_NOFOLLOW);
}

#[cfg(unix)]
fn platform_is_link_like(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(unix)]
fn is_no_follow_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum FileIdentity {
    Extended {
        volume_serial: u64,
        file_id: [u8; 16],
    },
    Legacy {
        volume_serial: u32,
        file_index: u64,
    },
}

#[cfg(windows)]
fn windows_handle_information(file: &File) -> io::Result<(FileIdentity, u32, u32)> {
    use std::mem::{size_of, MaybeUninit};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetFileType, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_TAG_INFO, FILE_ID_INFO,
    };

    let handle = file.as_raw_handle().cast();
    let mut id = MaybeUninit::<FILE_ID_INFO>::zeroed();
    // SAFETY: `id` is the exact writable structure requested by
    // FileIdInfo, and `handle` remains owned by `file`.
    let id_ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            id.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    let identity = if id_ok != 0 {
        // SAFETY: the successful API call initialized the structure.
        let id = unsafe { id.assume_init() };
        if id.FileId.Identifier.iter().any(|byte| *byte != 0) {
            Some(FileIdentity::Extended {
                volume_serial: id.VolumeSerialNumber,
                file_id: id.FileId.Identifier,
            })
        } else {
            None
        }
    } else {
        None
    };
    let identity = match identity {
        Some(identity) => identity,
        None => {
            let mut legacy = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
            // SAFETY: `legacy` is the exact writable structure requested by
            // GetFileInformationByHandle, and `handle` remains valid.
            let legacy_ok = unsafe { GetFileInformationByHandle(handle, legacy.as_mut_ptr()) };
            if legacy_ok == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the successful API call initialized the structure.
            let legacy = unsafe { legacy.assume_init() };
            let file_index =
                (u64::from(legacy.nFileIndexHigh) << 32) | u64::from(legacy.nFileIndexLow);
            if file_index == 0 {
                return Err(io::Error::other(
                    "the filesystem supplied no reliable guide identity",
                ));
            }
            FileIdentity::Legacy {
                volume_serial: legacy.dwVolumeSerialNumber,
                file_index,
            }
        }
    };

    let mut attributes = MaybeUninit::<FILE_ATTRIBUTE_TAG_INFO>::zeroed();
    // SAFETY: `attributes` is the exact writable structure requested by
    // FileAttributeTagInfo, and `handle` remains valid.
    let attributes_ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            attributes.as_mut_ptr().cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if attributes_ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful API call initialized the structure.
    let attributes = unsafe { attributes.assume_init() };

    // SAFETY: GetFileType only reads the valid open handle.
    let file_type = unsafe { GetFileType(handle) };
    Ok((identity, attributes.FileAttributes, file_type))
}

#[cfg(windows)]
fn path_identity(path: &Path, _metadata: &Metadata) -> io::Result<FileIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    validate_regular_handle(&file)?;
    handle_identity(&file)
}

#[cfg(windows)]
fn handle_identity(file: &File) -> io::Result<FileIdentity> {
    windows_handle_information(file).map(|(identity, _, _)| identity)
}

#[cfg(windows)]
fn validate_regular_handle(file: &File) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
    };

    let (_, attributes, file_type) = windows_handle_information(file)?;
    if file_type != FILE_TYPE_DISK
        || attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !file.metadata()?.is_file()
    {
        return Err(io::Error::other(
            "the opened guide handle is not a regular non-reparse disk file",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn configure_nonfollowing_open(options: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    options
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
}

#[cfg(windows)]
fn platform_is_link_like(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(windows)]
fn is_no_follow_error(_error: &io::Error) -> bool {
    false
}

#[cfg(windows)]
fn validate_explicit_path_spelling(path: &Path) -> Result<(), GuideInputError> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Prefix;

    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if raw.is_empty() {
        return Err(GuideInputError::InvalidPath {
            path: path.to_path_buf(),
            reason: "the path is empty",
        });
    }
    if crate::proven::windows_names::has_namespace_prefix(&raw) {
        return Err(GuideInputError::InvalidPath {
            path: path.to_path_buf(),
            reason: "device, named-pipe, and verbatim namespaces are not supported",
        });
    }
    match path.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_)) && !path.has_root() =>
        {
            return Err(GuideInputError::InvalidPath {
                path: path.to_path_buf(),
                reason: "drive-relative guide paths are not supported",
            });
        }
        Some(Component::RootDir) => {
            return Err(GuideInputError::InvalidPath {
                path: path.to_path_buf(),
                reason: "current-drive-root-relative guide paths are not supported",
            });
        }
        _ => {}
    }

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(_) => {}
                Prefix::UNC(server, share) => {
                    if crate::proven::windows_names::is_non_filesystem_share(
                        share.to_string_lossy().as_bytes(),
                    ) {
                        return Err(GuideInputError::InvalidPath {
                            path: path.to_path_buf(),
                            reason: "named-pipe and mailslot namespaces are not filesystem shares",
                        });
                    }
                    validate_windows_component(path, server, true)?;
                    validate_windows_component(path, share, true)?;
                }
                Prefix::DeviceNS(_)
                | Prefix::Verbatim(_)
                | Prefix::VerbatimDisk(_)
                | Prefix::VerbatimUNC(_, _) => {
                    return Err(GuideInputError::InvalidPath {
                        path: path.to_path_buf(),
                        reason: "device and verbatim path prefixes are not supported",
                    });
                }
            },
            Component::Normal(name) => validate_windows_component(path, name, true)?,
            Component::CurDir | Component::ParentDir | Component::RootDir => {}
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn validate_explicit_path_spelling(path: &Path) -> Result<(), GuideInputError> {
    if path.as_os_str().is_empty() {
        Err(GuideInputError::InvalidPath {
            path: path.to_path_buf(),
            reason: "the path is empty",
        })
    } else {
        Ok(())
    }
}

/// Validate one Windows path component. The verified kernel decides the
/// spelling rules; this glue supplies the component's UTF-16 code units and
/// the host's Unicode uppercase form of its text, and maps the verdict to the
/// diagnostic.
#[cfg(windows)]
fn validate_windows_component(
    path: &Path,
    component: &std::ffi::OsStr,
    explicit: bool,
) -> Result<(), GuideInputError> {
    use crate::proven::windows_names::{windows_component_verdict, WindowsComponentVerdict};
    use std::os::windows::ffi::OsStrExt;

    let invalid = |reason| {
        if explicit {
            GuideInputError::InvalidPath {
                path: path.to_path_buf(),
                reason,
            }
        } else {
            GuideInputError::InvalidName {
                name: component.to_string_lossy().into_owned(),
                reason,
            }
        }
    };

    let units: Vec<u16> = component.encode_wide().collect();
    let uppercase = component.to_string_lossy().to_uppercase();
    match windows_component_verdict(&units, &uppercase) {
        WindowsComponentVerdict::Ordinary => Ok(()),
        WindowsComponentVerdict::AlternateDataStream => {
            Err(invalid("alternate data stream syntax is not allowed"))
        }
        WindowsComponentVerdict::ForbiddenCharacter => Err(invalid(
            "the name contains a character Windows does not allow in filesystem names",
        )),
        WindowsComponentVerdict::TrailingSpaceOrDot => Err(invalid(
            "Windows path components may not end in a space or dot",
        )),
        WindowsComponentVerdict::ReservedDevice => Err(invalid(
            "a reserved DOS device alias is not an ordinary filesystem name",
        )),
    }
}

#[cfg(not(any(unix, windows)))]
compile_error!("safe guide opening is implemented only for Unix and Windows");

#[cfg(test)]
mod issue_101_tests {
    use super::{GuideAnchor, GuideAuthority};
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    const SENTINEL: &str = "ISSUE101_INTERNAL_GUIDE_BYTES_9a134c92";

    #[cfg(unix)]
    fn create_directory_link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).expect("create directory symlink");
    }

    #[cfg(windows)]
    fn create_directory_link(target: &Path, link: &Path) {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("execute mklink /J");
        assert!(
            output.status.success(),
            "real Windows junction capability is required for issue #101:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn direct_shared_opener_rejects_parent_containing_link_ancestor() {
        let temp = TempDir::new().expect("temporary fixture");
        let root = temp.path().join("root");
        let outside = temp.path().join("resolved-target");
        fs::create_dir_all(root.join("padding")).expect("padding directory");
        fs::create_dir(&outside).expect("outside target");
        fs::write(outside.join("guide.md"), SENTINEL).expect("outside guide");
        create_directory_link(&outside, &root.join("linked"));

        let configured = root.join("padding/../linked/guide.md");
        let anchor = GuideAnchor::new(&root).expect("guide anchor");
        let error = anchor
            .read(
                &configured,
                Path::new("padding/../linked/guide.md"),
                GuideAuthority::Explicit,
            )
            .expect_err("shared opener accepted a parent-containing linked ancestor");
        let diagnostic = error.to_string();

        assert!(
            diagnostic.contains("unsafe guide path")
                && diagnostic.contains("link or reparse point")
                && diagnostic.contains("padding/../linked/guide.md"),
            "{diagnostic}"
        );
        assert!(
            !diagnostic.contains(SENTINEL) && !diagnostic.contains(&outside.display().to_string()),
            "{diagnostic}"
        );
    }

    #[test]
    fn parent_classification_does_not_change_true_external_authority() {
        let temp = TempDir::new().expect("temporary fixture");
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir(&root).expect("root");
        fs::create_dir(&outside).expect("outside");
        let guide = outside.join("guide.md");
        fs::write(&guide, SENTINEL).expect("external guide");

        let anchor = GuideAnchor::new(&root).expect("guide anchor");
        let configured = root.join("../outside/guide.md");
        let content = anchor
            .read(
                &configured,
                Path::new("../outside/guide.md"),
                GuideAuthority::Explicit,
            )
            .expect("true external regular guide remains allowed");

        assert_eq!(content, SENTINEL);
        assert_eq!(
            fs::canonicalize(configured).expect("configured external guide"),
            fs::canonicalize(guide).expect("expected external guide")
        );
    }
}

#[cfg(test)]
mod reduction_glue_tests {
    //! Every outcome of the verified `proven::anchor` plans, executed through
    //! the shared opener's I/O glue.

    use super::{canonicalize_anchor_preserving_parent_order, GuideAnchor, GuideAuthority};
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    fn fixture() -> (TempDir, PathBuf) {
        let temp = TempDir::new().expect("temporary fixture");
        // Unix canonicalization removes symlinked temp ancestors such as
        // macOS's /var -> /private/var. Windows canonical paths use the
        // verbatim \\?\ namespace, which guide input rejects by design, so
        // Windows keeps the ordinary temp spelling.
        let base = if cfg!(windows) {
            temp.path().to_path_buf()
        } else {
            fs::canonicalize(temp.path()).expect("canonical fixture")
        };
        let root = base.join("root");
        fs::create_dir_all(root.join("sub")).expect("real subdirectory");
        fs::write(root.join("guide.md"), "in-anchor guide").expect("in-anchor guide");
        fs::write(root.join("file.txt"), "").expect("ordinary file");
        (temp, root)
    }

    fn explicit_error(root: &Path, spelling: &str) -> String {
        GuideAnchor::new(root)
            .expect("guide anchor")
            .read(
                &root.join(spelling),
                Path::new(spelling),
                GuideAuthority::Explicit,
            )
            .expect_err("the spelling must be rejected")
            .to_string()
    }

    #[test]
    fn reduction_through_real_directories_reads_the_in_anchor_guide() {
        let (_temp, root) = fixture();
        let content = GuideAnchor::new(&root)
            .expect("guide anchor")
            .read(
                &root.join("sub/./../guide.md"),
                Path::new("sub/./../guide.md"),
                GuideAuthority::Explicit,
            )
            .expect("a real-directory reduction stays in-anchor");
        assert_eq!(content, "in-anchor guide");
    }

    #[test]
    fn leaving_and_lexically_returning_fails_closed() {
        let (_temp, root) = fixture();
        let name = root.file_name().and_then(|name| name.to_str()).unwrap();
        let spelling = format!("../{name}/guide.md");
        let error = explicit_error(&root, &spelling);
        assert!(
            error.contains("leaves and then returns to its trust anchor"),
            "{error}"
        );
    }

    #[test]
    fn erased_component_must_be_a_directory() {
        let (_temp, root) = fixture();
        let error = explicit_error(&root, "file.txt/../guide.md");
        assert!(
            error.contains("a guide-path component before '..' is not a directory"),
            "{error}"
        );
    }

    #[test]
    fn erased_component_must_exist() {
        let (_temp, root) = fixture();
        let error = explicit_error(&root, "missing/../guide.md");
        assert!(
            error.contains("could not inspect the component before '..' in"),
            "{error}"
        );
    }

    #[test]
    fn reduction_back_to_the_anchor_names_no_guide() {
        let (_temp, root) = fixture();
        let error = explicit_error(&root, "sub/..");
        assert!(
            error.contains("names the trust anchor, not a regular file"),
            "{error}"
        );
    }

    #[test]
    fn in_anchor_walk_rejects_non_directory_ancestors_and_names_the_anchor() {
        let (_temp, root) = fixture();
        let error = explicit_error(&root, "file.txt/guide.md");
        assert!(
            error.contains("a guide-path ancestor below the trust anchor is not a directory"),
            "{error}"
        );
        let anchor = GuideAnchor::new(&root).expect("guide anchor");
        let error = anchor
            .read(&root, Path::new("."), GuideAuthority::Explicit)
            .expect_err("the anchor itself is not a guide")
            .to_string();
        assert!(
            error.contains("names the trust anchor, not a regular file"),
            "{error}"
        );
    }

    #[test]
    fn implicit_parent_containing_paths_fail_closed() {
        let (_temp, root) = fixture();
        let error = GuideAnchor::new(&root)
            .expect("guide anchor")
            .read(
                &root.join("sub/../guide.md"),
                Path::new("sub/../guide.md"),
                GuideAuthority::Implicit,
            )
            .expect_err("an implicit parent-containing path is never read")
            .to_string();
        assert!(
            error.contains("an implicit guide must remain beneath its trust anchor"),
            "{error}"
        );
    }

    #[test]
    fn anchor_resolution_resolves_each_prefix_before_its_parent() {
        let (_temp, root) = fixture();
        assert_eq!(
            canonicalize_anchor_preserving_parent_order(&root.join("sub/./..")).unwrap(),
            fs::canonicalize(&root).expect("canonical root")
        );
        assert_eq!(
            canonicalize_anchor_preserving_parent_order(&root.join("sub")).unwrap(),
            fs::canonicalize(root.join("sub")).expect("canonical subdirectory")
        );
        let error = canonicalize_anchor_preserving_parent_order(&root.join("file.txt/.."))
            .expect_err("a file before '..' is not a directory");
        assert!(
            error
                .to_string()
                .contains("an anchor component before '..' is not a directory"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod diagnostic_rendering_tests {
    use super::{render_path, GuideInputError, MAX_DIAGNOSTIC_CHARS};
    use std::path::Path;

    #[test]
    fn control_free_paths_render_as_written() {
        assert_eq!(
            render_path(Path::new("module space Ω/GUIDE.md")),
            "module space Ω/GUIDE.md"
        );
    }

    #[test]
    fn control_bearing_paths_use_the_reversible_form() {
        assert_eq!(
            render_path(Path::new("r\u{1b}[31mX\u{7f}\u{9b}\n\"\\/GUIDE.md")),
            "\"r\\u{001B}[31mX\\u{007F}\\u{009B}\\n\\\"\\\\/GUIDE.md\""
        );
    }

    #[test]
    fn invisible_scalars_select_the_reversible_form() {
        assert_eq!(
            render_path(Path::new("a\u{202e}b\u{200b}c\u{2028}d\u{e0041}")),
            "\"a\\u{202E}b\\u{200B}c\\u{2028}d\\u{E0041}\""
        );
        // A visible space-like scalar is not invisible.
        assert_eq!(render_path(Path::new("a\u{a0}b")), "a\u{a0}b");
    }

    #[test]
    fn cut_paths_mark_the_cut_after_the_closing_quote() {
        let clean = "a".repeat(MAX_DIAGNOSTIC_CHARS + 5);
        assert_eq!(
            render_path(Path::new(&clean)),
            format!("{}…", "a".repeat(MAX_DIAGNOSTIC_CHARS))
        );

        let control = format!("\u{1b}{}", "b".repeat(MAX_DIAGNOSTIC_CHARS + 5));
        assert_eq!(
            render_path(Path::new(&control)),
            format!("\"\\u{{001B}}{}\"…", "b".repeat(MAX_DIAGNOSTIC_CHARS - 1))
        );

        // The whole path selects the form, so a control beyond the cut still
        // yields the delimited reversible form of the shown prefix.
        let late_control = format!("{}\u{1b}", "c".repeat(MAX_DIAGNOSTIC_CHARS));
        assert_eq!(
            render_path(Path::new(&late_control)),
            format!("\"{}\"…", "c".repeat(MAX_DIAGNOSTIC_CHARS))
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_render_every_byte() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        assert_eq!(
            render_path(Path::new(OsStr::from_bytes(b"r\xFF/G"))),
            "\"\\x72\\xFF\\x2F\\x47\""
        );

        let long = [b"\xFF".as_slice(), &[b'd'; MAX_DIAGNOSTIC_CHARS]].concat();
        let rendered = render_path(Path::new(OsStr::from_bytes(&long)));
        assert!(
            rendered.starts_with("\"\\xFF\\x64")
                && rendered.ends_with("\\x64\"…")
                && rendered.matches("\\x").count() == MAX_DIAGNOSTIC_CHARS,
            "{rendered}"
        );
        assert!(!rendered.contains('\u{FFFD}'), "{rendered}");
    }

    #[cfg(windows)]
    #[test]
    fn ill_formed_windows_paths_render_every_code_unit() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let path = std::path::PathBuf::from(OsString::from_wide(&[0x0072, 0xD800]));
        assert_eq!(render_path(&path), "\"\\u{0072}\\u{D800}\"");
    }

    #[test]
    fn rejected_implicit_names_use_the_reversible_form() {
        let invalid = |name: &str| {
            GuideInputError::InvalidName {
                name: name.to_string(),
                reason: "test reason",
            }
            .to_string()
        };
        assert_eq!(
            invalid("GUIDE\u{1b}\u{9b}.md"),
            "invalid implicit guide name \"GUIDE\\u{001B}\\u{009B}.md\": test reason"
        );
        assert_eq!(
            invalid("sub\\GUIDE.md"),
            "invalid implicit guide name \"sub\\\\GUIDE.md\": test reason"
        );
        assert_eq!(
            invalid(&"n".repeat(MAX_DIAGNOSTIC_CHARS + 1)),
            format!(
                "invalid implicit guide name \"{}\"…: test reason",
                "n".repeat(MAX_DIAGNOSTIC_CHARS)
            )
        );
    }
}
