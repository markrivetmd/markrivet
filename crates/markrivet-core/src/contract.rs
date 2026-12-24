use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Half-open UTF-8 byte extent into the original file bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn slice(self, source: &str) -> Option<&str> {
        source.get(self.start..self.end)
    }

    pub fn len(self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub fn contains(self, pos: usize) -> bool {
        self.start <= pos && pos < self.end
    }

    /// True when the extents share a byte, or an insertion point lies strictly inside.
    pub fn overlaps(self, other: Span) -> bool {
        match (self.is_empty(), other.is_empty()) {
            (true, true) => self.start == other.start,
            (true, false) => other.start < self.start && self.start < other.end,
            (false, true) => self.start < other.start && other.start < self.end,
            (false, false) => self.start < other.end && other.start < self.end,
        }
    }
}

/// Selects one addressable unit. Stay ids share one namespace per document
/// (markstay §5.5): a heading's stay selects its section, a list item's child
/// stay selects the item, and any other stay selects its top-level block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Selector {
    Id {
        id: String,
    },
    /// Consecutive heading titles ending at the target section. A suffix of
    /// the full path is accepted; more than one match is an error.
    HeadingPath {
        path: Vec<String>,
    },
    FrontmatterKey {
        key: String,
    },
    /// A list item by place: the `index`-th (zero-based) direct item of the
    /// top-level lists in a section's own body, counted in document order
    /// as one sequence. `heading_path` matches as [`Selector::HeadingPath`]
    /// does; absent or `null` names the preamble before the first heading.
    /// Resolution refuses an item whose bytes repeat anywhere in the document.
    Position {
        #[serde(default)]
        heading_path: Option<Vec<String>>,
        index: u64,
    },
    Document,
    /// Stamp scope: every section, and list items only inside the sections a
    /// bound collection holds. Needs a project, so it never resolves through
    /// [`crate::Document`] alone.
    Collections,
}

#[doc(hidden)]
impl Selector {
    /// A position is accepted only by `get`, `set` and `update-item`. Every
    /// other selector-typed field calls this first, before any other check.
    pub fn require_not_position(&self, field: &str) -> Result<(), Diagnostic> {
        match self {
            Selector::Position { .. } => Err(Diagnostic::new(
                ErrorCode::InvalidRequest,
                format!(
                    "{field}: a position selector is accepted only by get, set and update-item; stamp the file to address the item by id"
                ),
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionPart {
    Title,
    Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Position {
    Start,
    End,
}

/// Guard scope for typed item writes. `field` is reserved: a field guard needs
/// schema, binding and structural dependencies plus whole-item invariant
/// checks under the writer lock, and none of that exists yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardScope {
    #[default]
    Action,
    Field,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    InvalidDeleteReceipt,
    DeleteReceiptTooLarge,
    /// A sole list's trailer includes a marker the item archive cannot preserve.
    ListTrailerRefused,
    /// A dropped list is cited, or its complete citation scope cannot be checked.
    ListCitationRefused,
    ArchiveCopyRefused,
    MoveRefused,
    PolicyConflict,
    PathRejected,
    /// A confined document was replaced by a nonregular file before its write-path open.
    TargetNotRegular,
    NotFound,
    UnsupportedSyntax,
    InvalidContent,
    MissingSelector,
    AmbiguousSelector,
    /// No exact source occurrence in the selected section's own body.
    MatchNotFound,
    /// More than one exact source occurrence, including overlapping ones.
    AmbiguousMatch,
    DuplicateId,
    GuardConflict,
    /// A delete target is outside the queue named by its collection precondition.
    CollectionConflict,
    InvalidSchema,
    /// A read cannot resolve the section a checkbox collection binds.
    MissingBinding,
    /// An explicitly requested query path was absent from collection discovery.
    QueryPathMissing,
    InvalidItem,
    StampRefused,
    StaleCursor,
    LockTimeout,
    ExternalChange,
    /// An Emacs buffer holds unsaved changes to the file (its `.#<name>`
    /// lock is live), or a lock beside it cannot be read.
    EditorLock,
    Io,
    CommitUncertain,
    LimitExceeded,
    OrphanMarker,
    UnaddressedMarker,
    MalformedMarker,
    /// The document or frontmatter key a write would create is already there.
    AlreadyExists,
    /// Commit mode: the path has a pending record recovery could not settle.
    PendingUnresolved,
    /// Commit mode, `on_dirty: refuse`: the file is not known clean.
    CommitRefused,
    /// `commit-pending` would not remove the named git lock.
    ClearLockRefused,
    /// `query` with `ready`: a wait that names no single task item, or a loop.
    UnresolvedWait,
    /// Git history cannot be inspected under the supported repository policy.
    HistoryUnavailable,
    /// A history request cannot fit its bounded response envelope.
    HistoryResourceLimit,
    HistoryRevisionMissing,
    HistoryRevisionUnreachable,
    HistoryGap,
    HistoryIdentityAmbiguous,
    HistoryTargetAbsent,
    HistoryKindChanged,
    HistoryLocationChanged,
    HistoryLocationUnsupported,
    HistoryLineageBoundary,
    HistoryChanged,
    HistoryNoPreviousVersion,
    /// A defect in Rivet itself; the message says whether a write may have landed.
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    SourceNotLive,
    SourceArchive,
    DestinationNotLive,
    DestinationArchive,
    NotNative,
    SoleItem,
    ReferenceDefinition,
    DestinationCarriesId,
    ArchivedId,
    ArchiveUnparsable,
    NewlineMismatch,
    ListShape,
    UnitMatches,
    FieldsChanged,
    MembershipChanged,
    FenceUnsupported,
    ProtectedUnit,
    ParentLevel,
    SiblingTitle,
}

/// Which document a [`CarrierBlocker`] addresses. One value, named rather than
/// assumed: a blocker is a position in the bytes **this operation read**, and
/// in nothing else.
///
/// That matters because a write can mint and refuse in the same pass. Stamping
/// `- ok\n- bad <b>\n` stamps the first item and refuses the second, and the
/// inserted marker shifts every byte after it, so the offset addresses the file
/// that was read and not the file that was written. A `preview` leaves the file
/// identical, which is why a migration reads positions from a preview and edits
/// the originals.
///
/// Once the bytes change, an offset is not translated, it is recomputed: read
/// again and take fresh positions. A guard does not rescue a stale one, because
/// only a document guard covers the whole file; a section, list or collection
/// guard hashes its own target, so it still matches after unrelated bytes
/// earlier in the file have moved every offset after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerOrigin {
    AsRead,
}

/// The first character that makes a markstay §3.4 carrier refuse, and the list
/// it sits in. One character can block every later item of its list, so every
/// refusal in that cascade reports the same `offset`: that, scoped to the file,
/// is the grouping key a migration report counts downstream refusals by.
///
/// Present only when the offender is in the document. A refusal over text the
/// caller supplied (an item's content, or the Markdown a typed insert renders
/// from fields) carries no blocker: the reason names the character, and the
/// caller holds that text already. Reporting an offset into rendered Markdown
/// would address a string nobody sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBlocker {
    pub origin: BlockerOrigin,
    /// The offending character, as written.
    pub character: String,
    /// Byte offset into the document as read.
    pub offset: usize,
    /// 1-based line.
    pub line: usize,
    /// 1-based count of Unicode scalar values from the start of `line` to the
    /// blocker, where `offset` is a byte count from the start of the file. Not
    /// a display column: a tab, a combining mark or an emoji built from several
    /// scalars will not line up with what an editor draws. It is the coordinate
    /// a `chars()` walk of the line produces, and `offset` the one a byte seek
    /// produces.
    pub column: usize,
    /// First line of the list whose source carries the blocker.
    pub list_line: usize,
    /// The list's own stay id, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_id: Option<String>,
}

#[doc(hidden)]
impl CarrierBlocker {
    /// `offset` is a byte offset into `text`, at a character boundary.
    pub fn new(
        text: &str,
        offset: usize,
        character: char,
        list_line: usize,
        list_id: Option<String>,
    ) -> Self {
        let (line, column) = position(text.as_bytes(), offset);
        CarrierBlocker {
            origin: BlockerOrigin::AsRead,
            character: character.to_string(),
            offset,
            line,
            column,
            list_line,
            list_id,
        }
    }
}

/// The 1-based column of the byte at `offset`: Unicode scalar values from the
/// start of its LF-delimited line, so a BOM counts on line 1. `bytes` need be
/// UTF-8 only before `offset`, which is at a character boundary.
pub(crate) fn column(bytes: &[u8], offset: usize) -> usize {
    let before = &bytes[..offset];
    let line_start = before
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);
    // Every scalar has exactly one byte that is not a continuation byte.
    let scalars = before[line_start..].iter().filter(|b| *b & 0xC0 != 0x80);
    scalars.count() + 1
}

/// The 1-based line and [`column`] of the byte at `offset`.
pub(crate) fn position(bytes: &[u8], offset: usize) -> (usize, usize) {
    let line = bytes[..offset].iter().filter(|b| **b == b'\n').count() + 1;
    (line, column(bytes, offset))
}

/// What in a file's own text made it unsupported.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SyntaxCause {
    NotUtf8,
    LoneCr,
    MultiLineMarker,
    OverlappingMarker,
    MdxMarker,
    ControlCharacter,
    BlockScalar,
    AnchorAliasTag,
    DuplicateKey,
    FrontmatterField,
}

impl SyntaxCause {
    /// One sentence saying what to write instead.
    fn supported_form(self) -> &'static str {
        match self {
            Self::NotUtf8 => "save the file as UTF-8",
            Self::LoneCr => "end every line with LF or CRLF",
            Self::MultiLineMarker => "keep the whole stay marker on one line",
            Self::OverlappingMarker => "close each stay marker before the next one opens",
            Self::MdxMarker => {
                "write the marker as an HTML comment, `<!-- stay:ID -->`, keeping its id"
            }
            Self::ControlCharacter => "remove the control character",
            Self::BlockScalar => "write the value as one quoted line",
            Self::AnchorAliasTag => {
                "write the value out, without anchors, aliases, tags or merge keys"
            }
            Self::DuplicateKey => "keep one line for the key",
            Self::FrontmatterField => {
                "write `key: value` on one line, or a list or mapping of single-line scalars; \
                 quote a value meant as text"
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Site {
    line: usize,
    column: usize,
    cause: SyntaxCause,
}

/// Where in the text it was read from a refused construct sits, if anywhere.
/// It is never serialized and every value equals every other: it reaches a
/// response only as the fields [`Diagnostic::apply_site`] sets, so a parse of
/// request text, a candidate or a historical blob emits none of them.
#[derive(Debug, Clone, Copy, Default)]
struct Recorded(Option<Site>);

impl PartialEq for Recorded {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Recorded {}

/// Machine-readable reason for refusing the explicit unowned lock form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockClearReason {
    PendingRecords,
    RepositoryUnknown,
    LockUnknown,
    LockMissing,
    UnsupportedLock,
    IdentityMismatch,
    LockRecent,
    ProcessUnknown,
    LiveGitProcess,
    LockInUse,
    IdentityOrRemoveFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<LockClearReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_reason: Option<MoveReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// For a file's own unsupported syntax: the [`column`] on `line`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    /// For a file's own unsupported syntax: what to write instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_form: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// For guard conflicts: the revision the target has now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// Proven first-parent origin of the current guarded revision, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_writer: Option<CurrentWriter>,
    #[serde(skip)]
    pub(crate) conflict: crate::conflict::Evidence,
    /// For §3.4 refusals: the character that blocked the carrier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<CarrierBlocker>,
    /// For a guard conflict on a position handle: where the one item that
    /// still has the guarded revision now sits. A hint the engine never
    /// applies; a retry with it is checked again under a fresh lock.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relocated: Option<Relocated>,
    #[serde(skip)]
    site: Recorded,
}

/// Git metadata for the commit that introduced the current guarded revision.
/// Git identities are descriptive metadata, not authenticated identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWriter {
    pub commit: String,
    pub author: String,
    /// Committer time as Unix seconds.
    pub time: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relocated {
    pub select: Selector,
}

#[doc(hidden)]
impl Diagnostic {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Diagnostic {
            code,
            message: message.into(),
            reason: None,
            move_reason: None,
            path: None,
            line: None,
            column: None,
            supported_form: None,
            span: None,
            id: None,
            current: None,
            current_writer: None,
            conflict: crate::conflict::Evidence::default(),
            blocker: None,
            relocated: None,
            site: Recorded(None),
        }
    }

    /// Record that the refused construct starts at byte `offset` of `bytes`,
    /// the whole text being parsed.
    pub(crate) fn with_site(mut self, bytes: &[u8], offset: usize, cause: SyntaxCause) -> Self {
        let (line, column) = position(bytes, offset);
        self.site = Recorded(Some(Site {
            line,
            column,
            cause,
        }));
        self
    }

    /// For a caller whose text is the file at `path`: set `path`, `line`,
    /// `column` and `supported_form` from the recorded site, all at once. A
    /// diagnostic with no site is left alone.
    pub(crate) fn apply_site(&mut self, path: &str) {
        if let Some(site) = self.site.0 {
            self.path = Some(path.to_string());
            self.line = Some(site.line);
            self.column = Some(site.column);
            self.supported_form = Some(site.cause.supported_form().to_string());
        }
    }

    /// This diagnostic as a parse that located nothing would give it.
    pub(crate) fn unlocated(mut self) -> Self {
        if self.site.0.is_some() {
            self.path = None;
            self.line = None;
            self.column = None;
            self.supported_form = None;
        }
        self
    }

    pub fn with_lock_reason(mut self, reason: LockClearReason) -> Self {
        self.reason = Some(reason);
        self
    }

    pub fn with_move_reason(mut self, reason: MoveReason) -> Self {
        self.move_reason = Some(reason);
        self
    }

    pub fn with_line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// A located diagnostic keeps its path: the position is in that file.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        if self.column.is_some() {
            return self;
        }
        let path = path.into();
        self.path = (!path.is_empty()).then_some(path);
        self
    }

    /// Preserve a diagnostic's location when a persisted report needs text.
    /// A located position is a response field and adds nothing to the text.
    pub(crate) fn detail(self) -> String {
        match self.path {
            Some(path) if self.column.is_none() => format!("{path:?}: {}", self.message),
            _ => self.message,
        }
    }

    pub fn with_blocker(mut self, blocker: CarrierBlocker) -> Self {
        self.blocker = Some(blocker);
        self
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

pub(crate) fn unsupported(message: impl Into<String>, span: Option<Span>) -> Diagnostic {
    let mut d = Diagnostic::new(ErrorCode::UnsupportedSyntax, message);
    d.span = span;
    d
}

/// The hex width of a revision digest: SHA-256 truncated to 128 bits. A
/// revision detects concurrent change, so the bound that matters is accidental
/// collision between the versions of one unit, not second-preimage resistance.
/// Every revision a caller holds is also echoed back through the response of
/// every read, so halving the width halves what a conversation carries.
pub const REVISION_HEX: usize = 32;

/// Versioned, domain-separated SHA-256, truncated to [`REVISION_HEX`]. Each
/// field is length framed; the kind is also visible so a guard of the wrong
/// kind is reported as such. Stored marker evidence is never a revision input:
/// callers pass current bytes.
pub fn revision(kind: &str, identity: &str, bytes: &[u8], dependencies: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for field in [
        b"rivet:revision:v1".as_slice(),
        kind.as_bytes(),
        identity.as_bytes(),
        bytes,
    ]
    .into_iter()
    .chain(dependencies.iter().copied())
    {
        h.update((field.len() as u64).to_be_bytes());
        h.update(field);
    }
    let digest = format!("{:x}", h.finalize());
    format!("rivet:v1:{kind}:{}", &digest[..REVISION_HEX])
}

/// The kind embedded in a revision string, if it is well formed.
pub fn revision_kind(revision: &str) -> Option<&str> {
    let rest = revision.strip_prefix("rivet:v1:")?;
    let (kind, hex) = rest.split_once(':')?;
    (hex.len() == REVISION_HEX && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(kind)
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn positions_count_lf_lines_and_scalars() {
        assert_eq!(position(b"", 0), (1, 1));
        assert_eq!(position(b"ab", 0), (1, 1));
        let multibyte = "a\u{e9}\u{1f600}x\n\u{e9}y";
        let at = |c| multibyte.find(c).unwrap();
        assert_eq!(position(multibyte.as_bytes(), at('x')), (1, 4));
        assert_eq!(position(multibyte.as_bytes(), at('y')), (2, 2));
        // A BOM is a scalar of line 1, as it is for a carrier blocker.
        assert_eq!(position("\u{feff}x".as_bytes(), 3), (1, 2));
        assert_eq!(position("\u{feff}a\nx".as_bytes(), 5), (2, 1));
        assert_eq!(position(b"ab\r\ncd\r\n", 5), (2, 2));
        // Only what lies before the offset has to decode.
        assert_eq!(position(b"ok\n\xc3\xa9\xff", 5), (2, 2));
    }

    #[test]
    fn a_site_reaches_a_response_only_through_apply_site() {
        let plain = Diagnostic::new(ErrorCode::UnsupportedSyntax, "synthetic");
        let sited = plain.clone().with_site(b"a\nbc", 3, SyntaxCause::LoneCr);
        assert_eq!(sited, plain);
        assert_eq!(
            serde_json::to_value(&sited).unwrap(),
            serde_json::to_value(&plain).unwrap()
        );
        let mut located = sited.clone();
        located.apply_site("notes.md");
        assert_eq!((located.line, located.column), (Some(2), Some(2)));
        assert!(located.supported_form.is_some());
        assert_ne!(located, sited);
        assert_eq!(
            located.clone().with_path("other.md").path.as_deref(),
            Some("notes.md")
        );
        assert_eq!(located.clone().detail(), "synthetic");
        assert_eq!(located.unlocated().path, None);
        let mut unsited = plain.clone();
        unsited.apply_site("notes.md");
        assert_eq!(serde_json::to_value(&unsited).unwrap().get("path"), None);
    }

    #[test]
    fn diagnostic_paths_omit_the_empty_root_and_survive_text_conversion() {
        let empty = Diagnostic::new(ErrorCode::PolicyConflict, "root event").with_path("");
        assert!(empty.path.is_none());
        assert!(serde_json::to_value(&empty).unwrap().get("path").is_none());
        assert_eq!(empty.detail(), "root event");
        let located = Diagnostic::new(ErrorCode::PolicyConflict, "archive changed")
            .with_path("archive/month/closed.md");
        assert_eq!(
            located.detail(),
            "\"archive/month/closed.md\": archive changed"
        );
        let reset = Diagnostic::new(ErrorCode::PolicyConflict, "root event")
            .with_path("archive/month")
            .with_path("");
        assert!(reset.path.is_none());
    }

    #[test]
    fn move_reasons_round_trip_the_shared_contract() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/request-contract.json")).unwrap();
        let reasons = cases
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["command"] == "move")
            .unwrap()["move_reasons"]
            .as_array()
            .unwrap();
        for reason in reasons {
            let decoded: MoveReason = serde_json::from_value(reason.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), *reason);
        }
        assert!(serde_json::from_value::<MoveReason>(serde_json::json!("unknown_reason")).is_err());
    }
}
