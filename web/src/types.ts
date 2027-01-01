// Mirrors the serde shapes of crates/protocol/src/types.rs and the local-engine/db crates.
// Timestamps are Unix seconds. Mastery scores are 0..1; Topic.masteryPct is 0..100.

export type ExplainerKind =
  | 'lesson'
  | 'quiz'
  | 'flashcards'
  | 'explainer'
  | 'cheatsheet'
  | 'board'
  | 'slideshow'
  | 'notebook'
  | 'test';
export type Difficulty = 'introductory' | 'intermediate' | 'advanced';
export type LinkRelation = 'prerequisite' | 'related' | 'next_step' | 'deep_dive';
export type SearchScope = 'all' | 'explainers' | 'flashcards' | 'messages' | 'attachments';
export type FlashcardRating = 'again' | 'hard' | 'good' | 'easy';
export type Theme = 'dark' | 'light';
export type Skin = 'classic' | 'modern' | 'minimalist';
export type EngineProvider = 'local_engine' | 'agy' | 'claude';
export type ReasoningEffort = 'low' | 'medium' | 'high' | 'xhigh' | 'max';
export type AgyEffort = ReasoningEffort;

export interface Topic {
  id: string;
  subjectId: string;
  slug: string;
  name: string;
  sortOrder: number;
  explainerCount: number;
  masteryPct: number;
}

export interface Subject {
  id: string;
  slug: string;
  name: string;
  color: string;
  icon: string;
  sortOrder: number;
  explainerCount: number;
  topics: Topic[];
}

/** A canonical syllabus (crates/db/src/syllabus.rs): the names lessons are filed under. */
export interface SyllabusTopic {
  name: string;
  code: string;
  aliases: string[];
}

export interface SyllabusSubject {
  name: string;
  code: string;
  aliases: string[];
  topics: SyllabusTopic[];
}

export interface Syllabus {
  id: string;
  name: string;
  isActive: boolean;
  isBuiltin: boolean;
  createdAt: number;
  targetDate?: number | null;
  subjects: SyllabusSubject[];
}

export interface SyllabusSummary {
  id: string;
  name: string;
  isActive: boolean;
  isBuiltin: boolean;
  createdAt: number;
  targetDate?: number | null;
  subjectCount: number;
  topicCount: number;
}

export interface ExamReadiness {
  targetDate: number;
  daysRemaining: number;
  readinessPct: number;
  coveragePct: number;
  recallPct: number;
  dueBeforeExam: number;
  pulledForward: number;
  sprintCount: number;
  openTraps: number;
  uncoveredUnits: number;
  dailyTarget: number;
}

export interface CoverageUnit {
  name: string;
  lessonCount: number;
  avgMastery: number;
  dueCards: number;
}

export interface CoverageSubject {
  name: string;
  lessonCount: number;
  avgMastery: number;
  dueCards: number;
  units: CoverageUnit[];
  uncovered: string[];
}

export interface SyllabusCoverage {
  syllabusId: string;
  syllabusName: string;
  unitCount: number;
  coveredCount: number;
  targetDate?: number | null;
  readiness?: ExamReadiness | null;
  subjects: CoverageSubject[];
}

export interface SyllabusList {
  syllabi: SyllabusSummary[];
  pendingUndoBatchId: string | null;
}

export interface ReclassifyReport {
  batchId: string | null;
  moved: { explainerId: string; title: string; subjectName: string; topicName: string | null }[];
  unmatched: string[];
}

export interface ExplainerSummary {
  id: string;
  slug: string;
  title: string;
  kind: ExplainerKind;
  difficulty: Difficulty;
  summary: string;
  subjectId: string | null;
  subjectName: string | null;
  subjectColor: string | null;
  topicId: string | null;
  topicName: string | null;
  tags: string[];
  pinned: boolean;
  masteryScore: number;
  currentVersion: number;
  dueCards: number;
  createdAt: number;
  updatedAt: number;
  lastStudiedAt: number | null;
}

export interface ExplainerVersion {
  version: number;
  note: string;
  createdAt: number;
}

export type TrailOrigin = 'made' | 'opened';

export interface TrailEntry {
  id: string;
  conversationId: string;
  seq: number;
  explainerId: string;
  slug: string;
  title: string;
  kind: ExplainerKind;
  version: number;
  currentVersion: number;
  origin: TrailOrigin;
  messageId: string | null;
  deleted: boolean;
  createdAt: number;
}

export interface ExplainerLink {
  sourceId: string;
  targetId: string;
  targetSlug: string;
  targetTitle: string;
  targetKind: ExplainerKind;
  targetMastery: number;
  relation: LinkRelation;
}

export interface Flashcard {
  id: string;
  explainerId: string;
  explainerTitle: string | null;
  front: string;
  back: string;
  hint: string | null;
  easeFactor: number;
  intervalDays: number;
  repetitions: number;
  lapses: number;
  dueAt: number;
  lastReviewedAt: number | null;
}

/** A card in an off-schedule drill; a `missed:` id is a quiz concept with no card to rate. */
export interface PracticeItem extends Flashcard {
  missed: boolean;
}

/** A card queued in a Pre-Exam Sprint, pulling forward cards due after the exam target date. */
export interface PreExamSprintItem extends Flashcard {
  pulledForward: boolean;
  retrievability: number;
  openTraps: number;
}

/** A recorded wrong belief that is still open. */
export interface Misconception {
  id: string;
  explainerId: string;
  concept: string;
  wrongBelief: string;
  correction: string;
  hits: number;
  lastHitAt: number;
  resolvedAt: number | null;
}

/** One Trap Check question: the correction among recorded wrong beliefs. */
export interface TrapQuestion {
  misconceptionId: string;
  explainerId: string;
  concept: string;
  /** `isTrap` marks the learner's own wrong belief. */
  options: { text: string; isTrap: boolean }[];
  correctIndex: number;
}

/** One practice exam question; nothing in it says which option is right. */
export interface ExamQuestion {
  id: string;
  explainerId: string;
  explainerTitle: string;
  concept: string;
  /** Empty for an open misconception: which statement about `concept` holds up. */
  prompt: string;
  options: string[];
}

export interface ExamResult {
  correct: number;
  total: number;
  /** Weakest first. */
  topics: { name: string; correct: number; total: number }[];
  misses: { id: string; explainerId: string; concept: string; prompt: string; picked: string }[];
}

export interface FlashcardSnapshot {
  cardId: string;
  explainerId: string;
  easeFactor: number;
  intervalDays: number;
  repetitions: number;
  lapses: number;
  dueAt: number;
  lastReviewedAt: number | null;
  explainerMasteryScore: number;
  explainerLastStudiedAt: number | null;
}

export interface ExplainerDetail extends ExplainerSummary {
  state: unknown;
  stateRevision: number;
  /** Values are the JSON text the page stored. */
  store: Record<string, unknown>;
  versions: ExplainerVersion[];
  links: ExplainerLink[];
  flashcards: Flashcard[];
  originChat?: ArtifactOriginChat | null;
}

/** The chat, and the reply in it, that made this artifact. */
export interface ArtifactOriginChat {
  conversationId: string;
  conversationTitle: string;
  messageId: string | null;
}

export interface ConceptGraph {
  nodes: ExplainerSummary[];
  edges: ExplainerLink[];
}

/** `q`, `dueOnly` and `pinnedOnly` are required by the backend deserializer. */
export interface SearchQuery {
  q: string;
  scope?: SearchScope;
  subject?: string;
  topic?: string;
  kind?: ExplainerKind;
  tag?: string;
  dueOnly: boolean;
  pinnedOnly: boolean;
  maxMastery?: number;
  limit?: number;
}

export interface SearchHit {
  hitType: 'explainer' | 'flashcard' | 'message' | 'attachment';
  id: string;
  explainerId: string | null;
  conversationId: string | null;
  slug: string | null;
  title: string;
  snippet: string;
  subjectName: string | null;
  topicName: string | null;
  kind: ExplainerKind | null;
  tags: string[];
  masteryScore: number | null;
  rank: number;
}

export interface StudyStats {
  totalExplainers: number;
  totalSubjects: number;
  totalFlashcards: number;
  dueFlashcards: number;
  averageMastery: number;
  totalQuizzesTaken: number;
}

export type StudySessionKind = 'quiz' | 'flashcards' | 'lab_fix' | 'trap_check' | 'cast_recap';

export interface StudySessionRecord {
  id: string;
  kind: StudySessionKind;
  explainerId: string | null;
  subjectId: string | null;
  subjectName: string | null;
  title: string;
  cardsReviewed: number;
  quizzesPassed: number;
  misconceptionsCleared: number;
  score: number | null;
  durationSecs: number;
  createdAt: number;
}

export interface StudyWindowStats {
  sessionsCompleted: number;
  activeDays: number;
  cardsReviewed: number;
  quizzesPassed: number;
  misconceptionsCleared: number;
}

export interface StudyDayPulse {
  date: string;
  sessionsCompleted: number;
  cardsReviewed: number;
  quizzesPassed: number;
  misconceptionsCleared: number;
}

export interface SubjectMasterySummary {
  subjectId: string;
  subjectName: string;
  subjectColor: string;
  lessonCount: number;
  averageMastery: number;
  sessionsCompleted: number;
}

export interface RepairedMisconceptionSummary {
  id: string;
  explainerId: string;
  explainerTitle: string;
  subjectName: string | null;
  concept: string;
  correction: string;
  resolvedAt: number;
}

export interface StudyDigest {
  generatedAt: number;
  week: StudyWindowStats;
  month: StudyWindowStats;
  days: StudyDayPulse[];
  subjects: SubjectMasterySummary[];
  repairedMisconceptions: RepairedMisconceptionSummary[];
  recentSessions: StudySessionRecord[];
}

export interface Conversation {
  id: string;
  title: string;
  subjectId: string | null;
  activeExplainerId: string | null;
  messageCount: number;
  createdAt: number;
  updatedAt: number;
}

export interface ToolCallRecord {
  id: string;
  name: string;
  summary: string;
  explainerId: string | null;
  ok: boolean;
  /** The background build this `make` queued. */
  build?: string;
}

/** One lesson being written behind the chat. Order views by `rev`, then `tick`. */
export interface LessonBuild {
  id: string;
  conversationId: string;
  messageId: string | null;
  kind: string;
  title: string;
  state: 'queued' | 'building' | 'saving' | 'done' | 'failed' | 'cancelled';
  explainerId: string | null;
  version: number | null;
  isUpdate: boolean;
  summary: string | null;
  retryable: boolean;
  startedMs: number | null;
  /** Live only: what the builder is doing now. */
  phase: 'researching' | 'drafting' | 'checking' | null;
  outline: string[];
  items: number;
  rev: number;
  tick: number;
}

export interface AttachmentRecord {
  id: string;
  conversationId: string | null;
  messageId: string | null;
  filename: string;
  mimeType: string;
  byteSize: number;
  extractedText?: string | null;
  pageCount: number | null;
  sourceApp?: string | null;
  createdAt: number;
}

export interface SourcePageWork {
  page: number;
  notes: string;
  inkStrokes: [number, number][][];
  updatedAt: number;
}

export interface SourceLessonLink {
  attachmentId: string;
  page: number;
  explainerId: string;
  explainerSlug: string;
  explainerTitle: string;
  explainerKind: ExplainerKind;
  explainerMastery: number;
  createdAt: number;
}

export interface ExplainerSourceLink {
  attachmentId: string;
  filename: string;
  page: number;
  pageCount: number | null;
  sourceApp?: string | null;
  createdAt: number;
}

export interface SourceWorkState {
  attachmentId: string;
  lastPage: number;
  zoom: number;
  hasViewState: boolean;
  pages: SourcePageWork[];
  lessons: SourceLessonLink[];
}

export interface SourceShowing {
  attachment: AttachmentRecord;
  kind: 'pdf' | 'image' | 'text' | 'pptx';
  /** Each page's text, in order. */
  pages: string[];
  /** Page `n` is the image at this address followed by `n`; absent when there is only text. */
  pageImageBase: string | null;
  work?: SourceWorkState;
}

export interface ChatMessage {
  id: string;
  conversationId: string;
  role: string;
  content: string;
  reasoning: string | null;
  toolCalls: ToolCallRecord[];
  attachments: AttachmentRecord[];
  createdAt: number;
}

export interface HardwareProfile {
  arch: string;
  isAppleSilicon: boolean;
  macosVersion: string;
  totalRamGb: number;
  recommendedRamBudgetGb: number;
  freeDiskGb: number;
  tier: string;
}

/** Lightest first. */
export type ModelTier = 'fast' | 'balanced' | 'smart' | 'genius';

export interface ModelCatalogItem {
  id: string;
  displayName: string;
  repoId: string;
  family: string;
  /** What the tutor is called when this model serves (`Gemma 4`), else the folder name. */
  shortName: string;
  /** The family's brand name for grouping; empty for any other family. */
  familyLabel: string;
  sizeGb: number;
  minRamGb: number;
  supportsVision: boolean;
  recommendedForHost: boolean;
  /** The most capable model that runs whole in this Mac's memory. Absent from an older app. */
  deepestForHost?: boolean;
  /** Tokens a second it should write on this Mac, when that can be told. */
  decodeTokS?: number | null;
  /** `decodeTokS` comes from replies on this Mac or Macs like it, not from a calculation. */
  speedMeasured?: boolean;
  /** 1 to 5; 0 or absent where nothing says. */
  intelligenceGrade?: number;
  speedGrade?: number;
  /** Writes at `PRODUCT.fastBadgeTokS` or more on this Mac. */
  isFastBadge?: boolean;
  /** Too small to put forward on a Mac with this much memory. */
  tinyForHost?: boolean;
  /** This Mac has less memory than `minRamGb`. */
  shortOfRam: boolean;
  fitLabel: string;
  /** `needs`: this Mac has less than `minRamGb`. This and the tiers are absent from an older app. */
  fit?: 'great' | 'tight' | 'needs';
  tier?: ModelTier | null;
  /** The tiers that mean this model on this Mac. */
  tierPicks?: ModelTier[];
  installed: boolean;
  localPath: string | null;
  /** The folder of the copy on disk, `name` or `org/name`; absent from an older app. */
  localId?: string | null;
}

export interface LocalEngineStatus {
  installed: boolean;
  installSource: string | null;
  binaryPath: string | null;
  /** The local engine build that is serving (`0.8.5`), when it can be read. */
  localEngineVersion: string | null;
  running: boolean;
  loading: boolean;
  offlineMode: boolean;
  baseUrl: string | null;
  activeModel: string | null;
  loadedModels: string[];
  /** Short name of the served model, from the backend's own naming. */
  servedModelName?: string | null;
  hardware: HardwareProfile;
  lastError: string | null;
  /** The engine crashed twice in a row and runs without its fast paths. */
  safeMode?: boolean;
}

export interface KioskStatus {
  active: boolean;
  hasPassword: boolean;
  autoEnter: boolean;
  /** Unix milliseconds until which unlock attempts are refused, when rate limited. */
  lockedUntilMs: number | null;
  failedAttempts: number;
  /** False off macOS: the lock is then only the app's own, not the system's. */
  supported: boolean;
}

export interface SetPasswordResult {
  status: KioskStatus;
  recoveryCode: string;
}

export interface EnableKioskResult {
  status: KioskStatus;
  /** Present exactly once: when this call created the password. */
  recoveryCode?: string;
}

/** The brackets the tutor reads on every turn: you change these, never the tutor. */
export interface LearnerProfile {
  configured: boolean;
  who: string;
  location: string;
  useCase: string;
  level: string;
  answerLength: string;
  sources: string;
  hates: string;
  risk: string;
  language: string;
}

export interface InstallProgress {
  stage: string;
  message: string;
  percent: number | null;
  bytesDone: number | null;
  bytesTotal: number | null;
  done: boolean;
  error: string | null;
}

export interface ModelCleanupReport {
  removedCount: number;
  reclaimedBytes: number;
}

export interface AgyModel {
  id: string;
  label: string;
  efforts?: ReasoningEffort[];
  variantIds?: Record<string, string>;
}

export interface AgyStatus {
  installed: boolean;
  binaryPath: string | null;
  models: AgyModel[];
  defaultModel: string | null;
  efforts: AgyEffort[];
  error: string | null;
  engineProvider: EngineProvider;
  agyModel: string | null;
  agyEffort: AgyEffort;
  offlineMode: boolean;
}

export interface ClaudeModel {
  id: string;
  label: string;
  efforts: ReasoningEffort[];
}

export interface ClaudeCliStatus {
  installed: boolean;
  binaryPath: string | null;
  version: string | null;
  models: ClaudeModel[];
  defaultModel: string | null;
  efforts: ReasoningEffort[];
  error: string | null;
  engineProvider?: EngineProvider;
  claudeModel?: string | null;
  claudeEffort?: ReasoningEffort;
  offlineMode?: boolean;
}

export interface EnginesStatus {
  provider: EngineProvider;
  offlineMode: boolean;
  localEngine: LocalEngineStatus;
  agy: Omit<AgyStatus, 'engineProvider' | 'agyModel' | 'agyEffort' | 'offlineMode'>;
  claude: Omit<ClaudeCliStatus, 'engineProvider' | 'claudeModel' | 'claudeEffort' | 'offlineMode'>;
  agyModel: string | null;
  agyEffort: ReasoningEffort;
  claudeModel: string | null;
  claudeEffort: ReasoningEffort;
}

export interface Settings {
  theme: Theme | string;
  skin?: Skin | string;
  offlineMode: boolean;
  activeModel: string | null;
  onboardingCompleted: boolean;
  updateUrl?: string | null;
  telemetryEnabled?: boolean;
  kioskAllowAirdrop?: boolean;
  thinkingEnabled?: boolean;
  customInstructions?: string | null;
  keepAwake?: boolean;
  /** The first steps were taken or skipped. An older app does not say. */
  walkthroughCompleted?: boolean;
  engineProvider?: EngineProvider;
  agyModel?: string | null;
  agyEffort?: AgyEffort;
  claudeModel?: string | null;
  claudeEffort?: ReasoningEffort;
  /** A key for an external model server was entered. The key itself is never sent to the UI. */
  localEngineApiKeySet?: boolean;
}

/** A study file that just landed in Downloads (AirDrop) or was opened with Didactum. */
export interface AirDropArrival {
  id: string;
  path: string;
  filename: string;
  sizeBytes: number;
  kind: 'image' | 'pdf' | 'docx' | 'pptx' | string;
  viaAirdrop?: boolean;
  title?: string | null;
  sourceApp?: string | null;
  serviceAction?: 'flashcards' | 'ask' | string | null;
  originalChars?: number | null;
  keptChars?: number | null;
}

export type UpdateChannel = 'stable' | 'beta' | 'nightly';

/** The app's own update, staged quietly while the learner studies. */
export interface AppUpdateStatus {
  state: 'idle' | 'up_to_date' | 'available' | 'staging' | 'ready' | 'blocked' | 'error';
  currentVersion: string;
  latestVersion?: string;
  notes?: string;
  source?: string;
  sourceOrigin?: 'env' | 'settings' | 'default';
  blocked?: 'no_source' | 'offline_mode' | 'dev_build' | 'read_only_volume' | 'needs_user_applications_fallback' | 'kiosk_active' | 'unsigned_build';
  message?: string;
  mode?: 'live' | 'native';
  liveReady?: boolean;
  /** The release channel this Mac follows. */
  channel?: UpdateChannel;
  /** A verified disk image to install by hand, when the app cannot swap itself. */
  dmgPath?: string;
}

export interface AppUpdateReady {
  version: string;
  notes: string;
  mode?: 'live' | 'native';
  liveReady?: boolean;
}

export interface HotUpdateApplied {
  version: string;
  buildSha?: string | null;
  notes: string;
}

/** One learner on a shared Mac. Kiosk Mode, the AI engine and updates are machine-wide. */
export interface ProfileSummary {
  id: string;
  name: string;
  color: string;
  createdAt: number;
  lastUsedAt: number;
}

export interface ProfilesState {
  activeProfileId: string;
  profiles: ProfileSummary[];
}

/** What every `profiles_*` change returns: the registry and the learner it was about. */
/** What merging a learner archive changed; nothing local is ever removed. */
export interface ArchiveMergeReport {
  lessonsAdded: number;
  lessonsUpdated: number;
  lessonsKeptNewer: number;
  flashcardsAdded: number;
  flashcardsMerged: number;
  quizAttemptsAdded: number;
  quizAttemptsPreserved: number;
}

export interface ArchiveSyncReport {
  merge: ArchiveMergeReport;
  archivesMerged: number;
}

export interface ProfilesReply extends ProfilesState {
  profile?: ProfileSummary;
}

export interface AppInfo {
  contentOrigin: string;
  appOrigins: string[];
  runtimeVersion: string;
  dataDir: string;
  theme: Theme | string;
  skin?: Skin | string;
  studyStats: StudyStats;
  localEngineStatus: LocalEngineStatus;
  kioskStatus: KioskStatus;
  learnerProfile: LearnerProfile;
  profiles?: ProfilesState;
}

export interface Showing {
  token: string;
  url: string;
  explainer: ExplainerDetail;
  sources?: ExplainerSourceLink[];
}

export interface LibraryChanged {
  explainerId?: string;
  slug?: string;
  version?: number;
  /** The explainer is the recap of a Cast session that just ended. */
  castRecap?: boolean;
  fresh?: boolean;
  title?: string;
  kind?: string;
  /** Set when a background build saved this, with the chat that asked for it. */
  conversationId?: string;
  buildId?: string;
}

export type AirPlayTrustPolicy = 'lan_peers' | 'paired_only' | 'disabled';

export interface StudySlidePulse {
  slideIndex: number;
  gotIt: number;
  lost: number;
}

export interface StudyConceptMiss {
  concept: string;
  count: number;
}

export interface StudyPulseSummary {
  gotIt: number;
  lost: number;
  slides?: StudySlidePulse[];
  missedConcepts?: StudyConceptMiss[];
}

export interface CastStudyStatus {
  explainerId: string;
  title: string;
  url: string;
  qrSvg: string;
  followers?: number;
  pulse?: StudyPulseSummary;
}

export interface CastStatus {
  running: boolean;
  port: number | null;
  lanIp: string | null;
  url: string | null;
  httpsUrl: string | null;
  loopbackBaseUrl: string | null;
  streamToken: string | null;
  pin: string | null;
  sessionToken: string | null;
  qrSvg: string | null;
  connectedDevice: string | null;
  lastFrameAt: number | null;
  frameSeq: number;
  width: number | null;
  height: number | null;
  sightEnabled: boolean;
  captureIntervalSecs: number;
  snapshotCount: number;
  airplayReady: boolean;
  dialReady: boolean;
  displayName?: string;
  activeVersion?: string;
  trustedDeviceCount?: number;
  airplayPolicy?: AirPlayTrustPolicy;
  /** The lesson followers can open at `/study`. */
  study?: CastStudyStatus | null;
}

export interface CastFrameEvent {
  deviceName: string;
  width: number | null;
  height: number | null;
  frameSeq: number;
  capturedCount: number;
  capturedNewSnapshot: boolean;
  capturedAt: number;
}

export interface CastSnapshot {
  id: string;
  seq: number;
  capturedAt: number;
  deviceName: string;
  mimeType: string;
  sizeBytes: number;
  changeScore: number;
  tileMaxDelta?: number;
  path: string;
  width?: number;
  height?: number;
}

export interface CastFramePayload {
  deviceName: string;
  mimeType: string;
  dataBase64: string;
  frameSeq: number;
  capturedAt: number;
  width: number | null;
  height: number | null;
}

export interface CastSnapshotData {
  snapshot: CastSnapshot;
  dataBase64: string;
}

export interface CastPeer {
  name: string;
  url: string;
  host: string;
  port: number;
  https: boolean;
}

export interface AirPlayDisplay {
  name: string;
  host: string;
}

export interface CastDiscoveryResult {
  peers: CastPeer[];
  airplayDisplays: AirPlayDisplay[];
  localNetworkBlocked: boolean;
  diagnostic: string | null;
}

export interface CastSendStatus {
  sending: boolean;
  targetName: string | null;
  targetUrl: string | null;
  source: string;
  frameSeq: number;
  error: string | null;
  needsPin: boolean;
}

export type SightStatus =
  | 'idle'
  | 'watching'
  | 'analyzing'
  | 'caught_up'
  | 'paused'
  | 'offline_unavailable'
  | 'error';

export type SightVerdict = 'on_track' | 'nudge' | 'misconception' | 'milestone' | 'observing';

export interface SightFeedback {
  snapshotId: string;
  seq: number;
  capturedAt: number;
  analyzedAt: number;
  deviceName: string;
  verdict: SightVerdict;
  headline: string;
  feedback: string;
  observation: string;
  suggestedPrompt: string | null;
  topic: string | null;
  wrongBelief?: string | null;
}

export interface SightBeat {
  seq: number;
  snapshotId?: string | null;
  capturedAt: number;
  observation: string;
  verdict: SightVerdict;
}

export interface AudioUtterance {
  seq: number;
  source: string;
  startedAtMs: number;
  endedAtMs: number;
  isFinal: boolean;
  text: string;
  linkedSnapshotId: string | null;
}

export interface CastSightState {
  status: SightStatus;
  enabled: boolean;
  lastAnalyzedSeq: number;
  latestSettledSeq: number;
  lagFrames: number;
  lastAnalyzedAt: number | null;
  lastLatencyMs: number | null;
  currentFeedback: SightFeedback | null;
  timeline: SightBeat[];
  recentUtterances?: AudioUtterance[];
  lastOcrText?: string | null;
  vlmCalls?: number;
  vlmSkippedSemantic?: number;
  error: string | null;
}

export interface PhoneDropSession {
  url: string;
  qrSvg: string;
  token: string;
}

export interface PhoneDropAttachedEvent {
  conversationId?: string | null;
  attachment: AttachmentRecord;
}

export type DeletedItemKind = 'explainer' | 'conversation';

export interface DeletedItem {
  itemType: DeletedItemKind;
  id: string;
  title: string;
  kind: ExplainerKind | null;
  summary: string;
  subjectName: string | null;
  subjectColor: string | null;
  topicName: string | null;
  itemCount: number;
  deletedAt: number;
  expiresAt: number;
}

/* ---- Code mode, licence and this Mac ---- */

export interface CodingAgent {
  id: string;
  name: string;
  /** What connecting does: run on the local model, add it to the choices, or add a tool. */
  effect: 'default' | 'model' | 'tool';
  detected: boolean;
  enrolled: boolean;
  configPath: string;
  backupPath: string | null;
  /** Unified diff of the change connecting makes (or made). */
  diff: string;
  problem: string | null;
  /** The entry of the person's own that already points the agent at this model. */
  via?: string | null;
  /** What is left to do in the agent itself. */
  nextStep?: string | null;
}

export interface AgentList {
  agents: CodingAgent[];
  model: string | null;
  gatewayUrl: string;
  problem: string | null;
}

export interface AgentTraffic {
  localWordsWritten: number;
  externalWordsSent: number;
  requests: {
    id: number;
    at: number;
    agent: string;
    path: string;
    words: number;
    ms: number;
    ok: boolean;
    /** Tokens a second while the model was writing. */
    tokS: number | null;
    /** Still being written. */
    live: boolean;
  }[];
}

export interface LicenseStatus {
  state: 'always_unlocked' | 'trial' | 'licensed' | 'owned' | 'free';
  unlocked: boolean;
  plan: string | null;
  daysLeft: number | null;
  expires: string | null;
  fallbackVersion: string | null;
  account?: LicenseAccount | null;
}

/** What the licence server last said about the account. */
export interface LicenseAccount {
  paidMonths: number | null;
  monthsToOwn: number | null;
  pausedUntil: string | null;
  org: { name: string; seatsUsed: number | null; seatLimit: number | null } | null;
  devices: { id: string; name: string | null; lastSeenAt: string | null; current: boolean }[];
  addons: { id: string; versionCap: string | null; seats: number | null; expiresAt: string | null; status: string | null }[];
  portalUrl: string | null;
}

export type TaskKind = 'summarize' | 'organize' | 'draft' | 'transform';
export type TaskRefusal = 'outside' | 'missing' | 'exists' | 'unreadable' | 'unread' | 'changed' | 'cutOff' | 'broken' | 'failed';

export interface TaskStep {
  id: 'look' | 'choose' | 'read' | 'write' | 'check';
  state: 'running' | 'done' | 'failed';
  path: string | null;
  count: number | null;
}

export interface TaskChange {
  id: number;
  action: 'create' | 'edit' | 'move' | 'page';
  path: string;
  from: string | null;
  added: number;
  removed: number;
  diff: { sign: '+' | '-' | ' ' | '@'; text: string }[];
  applied: boolean;
  refused: TaskRefusal | null;
}

/** One task in one folder, as the backend holds it. */
export interface FolderTask {
  folder: { name: string; path: string } | null;
  status: 'ready' | 'running' | 'review' | 'answered' | 'applied' | 'stopped' | 'failed';
  kind: TaskKind | null;
  instruction: string;
  steps: TaskStep[];
  answer: string;
  changes: TaskChange[];
  skipped: { path: string; reason: TaskRefusal }[];
  canUndo: boolean;
  error: string | null;
}

export interface HardwareReport {
  chip: string;
  gpuCores: number | null;
  arch: string;
  macosVersion: string;
  ramGb: number;
  dramBwGbs?: number | null;
  tier: string;
  recommendedModels: string[];
  /** How the local model did on its last real reply. */
  measured: { activeModel: string; decodeTokS: number; promptTokS: number; ttftMs: number; ssdWritesBytes: number } | null;
  /** What the engine wrote to disk while this Mac was measured. */
  probeWritesBytes?: number | null;
}
