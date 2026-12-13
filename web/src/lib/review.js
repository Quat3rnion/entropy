// Review patches come from the verifier and do not contain rename or combined hunks.
// Use the ---/+++ headers rather than splitting the sometimes ambiguous diff --git label.
function pathOf(header) {
  let path = header.replace(/\t$/, '');
  if (path.startsWith('"') && path.endsWith('"')) {
    const bytes = [], quoted = path.slice(1, -1);
    const escapes = {'"': 34, '\\': 92, a: 7, b: 8, t: 9, n: 10, v: 11, f: 12, r: 13};
    for (let i = 0; i < quoted.length; i++) {
      const ch = quoted[i];
      if (ch !== '\\') bytes.push(ch.charCodeAt(0));
      else if (/^[0-3][0-7]{2}$/.test(quoted.slice(i + 1, i + 4))) {
        bytes.push(parseInt(quoted.slice(i + 1, i + 4), 8)); i += 3;
      } else {
        const code = escapes[quoted[++i]];
        if (code === undefined) return '';
        bytes.push(code);
      }
    }
    path = new TextDecoder().decode(new Uint8Array(bytes));
  }
  return /^[ab]\//.test(path) ? path.slice(2) : '';
}

export function reviewFiles(patch) {
  const files = [];
  let file, from, old, next, oldLeft = 0, newLeft = 0;
  for (const t of String(patch ?? '').split('\n')) {
    if (!t) continue;
    let anchor, k = 'meta';
    if (oldLeft || newLeft) {
      if (t.startsWith('-') && oldLeft) {
        anchor = {path: file.path, line: old++, side: 'old'}; oldLeft--; k = 'del';
      } else if (t.startsWith('+') && newLeft) {
        anchor = {path: file.path, line: next++, side: 'new'}; newLeft--; k = 'add';
      } else if (t.startsWith(' ') && oldLeft && newLeft) {
        anchor = {path: file.path, line: next++, side: 'new'}; old++; oldLeft--; newLeft--; k = 'ctx';
      }
    } else if (t.startsWith('diff --git ')) {
      file = {path: '', lines: []}; files.push(file); from = '';
    } else if (file && t.startsWith('--- ')) from = pathOf(t.slice(4));
    else if (file && t.startsWith('+++ ')) file.path = pathOf(t.slice(4)) || from;
    else if (file) {
      const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(t);
      if (hunk) {
        old = Number(hunk[1]); oldLeft = Number(hunk[2] ?? 1);
        next = Number(hunk[3]); newLeft = Number(hunk[4] ?? 1); k = 'hunk';
      }
    }
    file?.lines.push({k, t, anchor: anchor?.path ? anchor : null});
  }
  return files;
}

const keyFor = ({path, line, side}) => JSON.stringify([path, line, side]);
export const reviewLocation = row => row.line == null ? 'General' : `${row.path}:${row.line}${row.side === 'old' ? ' (old)' : ''}`;
export function reviewThreads(attempt, comments = []) {
  const inline = new Map(), history = new Map(), general = [], unresolved = [];
  for (const comment of comments) {
    if (!comment.resolved_at) unresolved.push(comment);
    if (attempt !== comment.attempt_id) {
      const rows = history.get(comment.attempt_id) ?? [];
      rows.push(comment); history.set(comment.attempt_id, rows);
    } else if (comment.line == null) general.push(comment);
    else {
      const key = keyFor(comment), rows = inline.get(key) ?? [];
      rows.push(comment); inline.set(key, rows);
    }
  }
  return {general, history, unresolved, at: anchor => inline.get(keyFor(anchor)) ?? []};
}

export function secondaryCandidate(card, review) {
  const revision = review?.checks?.candidate_revision;
  if (card.status !== 'review' || card.phone_workspace_notice || card.parent_id ||
      !review?.attempt_id || review.publish_requested || review.checks?.regression !== 'passed' ||
      !['draft_pr', 'approval', 'auto_merge'].includes(review.publish_policy)) return null;
  return typeof revision === 'string' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(revision) ? revision : null;
}

// The controller completes the card locally, without publication, for patch_only and for delegated child cards
// (board/review.rs). GET /api/cards/:id sets parent_id for an assignment; a board row can still carry the body marker.
const CHILD_MARKERS = ['entropy:delegated-child:v1\n', 'entropy:assigned-child:v1\n'];
export function localCompletion(card, review) {
  if (!review) return false;
  return review.publish_policy === 'patch_only' || !!card?.parent_id
    || CHILD_MARKERS.some(marker => typeof card?.body === 'string' && card.body.startsWith(marker));
}

// t_f72b10cd: an armed local approval belongs to this card, attempt, policy and candidate revision only.
export const localApprovalKey = (card, review) => JSON.stringify([card?.project_id ?? '', card?.id ?? '', review?.attempt_id ?? '',
  review?.publish_policy ?? '', review?.checks?.candidate_revision ?? '']);

export const PUBLISH_POLICIES = {
  patch_only: {label: 'Local patch only', detail: 'Keep the candidate as a local patch. Do not contact a forge.'},
  draft_pr: {label: 'Draft PR or MR', detail: 'Open a draft pull or merge request.'},
  approval: {label: 'Human approval', detail: 'Require human approval before merge.'},
  auto_merge: {label: 'Auto-merge', detail: 'Allow merge after the required checks pass.'},
};
