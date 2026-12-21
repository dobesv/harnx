// SPDX-License-Identifier: MIT OR Apache-2.0

export interface RuntimeConfig {
  public_base: string;
  api_base: string;
  auth_required: boolean;
}

export interface BrowserActor {
  github_user_id: number;
  login: string;
}

export interface SessionInfo {
  actor: BrowserActor;
  csrf_token: string;
  expires_at: string;
}

export interface RepoName {
  owner: string;
  name: string;
}

export interface Repository {
  id: number;
  name: RepoName;
  default_branch: string;
}

export type Source = 'github' | 'local';

export interface WorktreePin {
  mapping: string;
  fingerprint: string;
}

export interface Snapshot {
  repo: Repository;
  source: Source;
  base_sha: string;
  head_sha: string;
  merge_base_sha: string;
  worktree: WorktreePin | null;
}

export interface FileEntry {
  status: string;
  old_path: string | null;
  new_path: string | null;
  old_id: string | null;
  new_id: string | null;
  old_mode: string | null;
  new_mode: string | null;
  additions: number | null;
  deletions: number | null;
  binary: boolean;
  large: boolean;
}

export interface BranchContext {
  base: string | null;
  head: string | null;
  remote_head_matches_pin: boolean;
}

export interface PullRequest {
  number: number;
  url: string;
  state: string;
}

export interface PrLinks {
  pull_request: PullRequest | null;
  open_url: string | null;
  unavailable: boolean;
}

export type ReviewTarget =
  | {
      kind: 'commit';
      repo_id: number;
      head_sha: string;
    }
  | {
      kind: 'local_commit';
      repo_id: number;
      head_sha: string;
    }
  | {
      kind: 'worktree';
      repo_id: number;
      mapping: string;
      head_sha: string;
      fingerprint: string;
    }
  | {
      kind: 'plan';
      plan_url: string;
      /** Browser only: the `?token=` from the plan link, sent back as `X-Review-Token`. */
      token?: string | null;
    };

export interface Comparison {
  snapshot: Snapshot;
  target: ReviewTarget;
  files: FileEntry[];
  url: string;
  branches: BranchContext;
  pr: PrLinks;
}

export type ReviewAuthor =
  | {
      kind: 'github';
      github_user_id: number;
      login: string;
    }
  | {
      kind: 'machine';
      principal: string;
    };

export type Side = 'old' | 'new';

export interface Quote {
  side: Side;
  start: number;
  end: number;
  text: string;
  blob_id: string;
}

export interface PlanLines {
  start: number;
  end: number;
}

export interface PlanQuote {
  start: number;
  end: number;
  text: string;
}

export interface PlanAnchor {
  item_url: string;
  revision?: number;
  lines?: PlanLines;
  quote?: PlanQuote | null;
}

export interface CommentAnchor {
  snapshot?: Snapshot;
  file?: FileEntry;
  quote?: Quote | null;
  plan?: PlanAnchor;
  url: string;
}

export interface ReviewReply {
  id: string;
  author: ReviewAuthor;
  body: string;
  created_at: string;
}

export interface ReviewComment {
  id: string;
  author: ReviewAuthor;
  content_version: number;
  version: number;
  body: string;
  anchor: CommentAnchor;
  replies: ReviewReply[];
  completed: boolean;
  created_at: string;
  updated_at: string;
}

export interface SelectedComment {
  id: string;
  content_version: number;
}

export interface ReviewerReady {
  author: ReviewAuthor;
  selected: SelectedComment[];
}

export interface ReviewDoc {
  repository?: Repository | null;
  target: ReviewTarget;
  generation: string;
  url: string;
  comments: ReviewComment[];
  reviewers: Record<string, ReviewerReady>;
  created_at: string;
  updated_at: string;
}

export interface ReviewVersion {
  revision: number;
  review: ReviewDoc;
}

export interface CreatedReviewVersion extends ReviewVersion {
  comment_id?: string | null;
}

export interface ComparisonWithReview extends Comparison {
  review: ReviewVersion | null;
}

export interface FileContent {
  file: FileEntry;
  old_content: string | null;
  new_content: string | null;
  patch: string | null;
  placeholder: string | null;
}

export interface LineSelection {
  side: Side;
  start: number;
  end: number;
}

export interface ViewedFile {
  base_sha: string;
  merge_base_sha: string;
  path: string;
  old_id: string | null;
  new_id: string | null;
  viewed: boolean;
  collapsed: boolean;
}

export interface ViewedState {
  generation: string;
  github_user_id: number;
  files: Record<string, ViewedFile>;
}

export interface ViewedVersion {
  revision: number;
  viewed: ViewedState;
  review?: ReviewVersion;
}

export interface InvalidateEvent {
  reason: 'initial' | 'review' | 'viewed' | 'overflow' | 'resync' | 'reconcile';
  generation?: string;
  review_revision?: number;
  viewed_revision?: number;
}

export interface ApiErrorBody {
  error: string;
  message: string;
  retry_after_seconds?: number;
}

export type PlanItemKind = 'index' | 'task' | 'note';

export interface PlanItemView {
  url: string;
  kind: PlanItemKind;
  title: string;
  content: string;
  revision: number;
}

export type AttachmentPreviewKind = 'html' | 'image' | 'none';

export type AttachmentRefusalReason = 'missing' | 'unavailable' | 'too_large' | 'no_preview';

export interface AttachmentView {
  url: string;
  mime_type: string | null;
  size: number | null;
  referenced_by: string[];
  preview: AttachmentPreviewKind;
  eligible: boolean;
  reason?: AttachmentRefusalReason;
  /** Where to load the attachment from: its own origin. Null when it can't be shown. */
  href: string | null;
}

export interface StaleComment {
  current_revision: number | null;
}

export interface PlanReviewView {
  plan_url: string;
  page_url: string;
  max_attachment_bytes: number;
  /** False when the server has no attachment origin configured. */
  attachments_enabled: boolean;
  review: ReviewVersion;
  items: PlanItemView[];
  attachments: AttachmentView[];
  stale_comments: Record<string, StaleComment>;
}

export type PlanUnsettledPhase = 'retry_original' | 'rebase' | 'reconcile_original';

export interface PlanCreatePayload {
  generation: string;
  body: string;
  item_url: string;
  revision?: number;
  lines?: PlanLines;
}

export interface UnsettledAttempt {
  key: string;
  body: string;
  planPayloads?: PlanCreatePayload[];
  planPhase?: PlanUnsettledPhase;
}
