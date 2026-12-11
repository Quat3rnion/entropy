// Ultra-plan mode (card t_91ba88ec), slice 3: the pure rules of the plan review surface.
// Every guard here mirrors a controller rule in crates/harness/src/board/plans.rs, so the
// panel disables what the controller would refuse and states honestly why. Nothing here
// talks to the network; the view does the fetching.

import {usd, limitProblem} from './spending.js';

// The five plan states, in the controller's order. An unknown state renders as-is
// (never as a known one), the same honest fallback the other status maps use.
export const PLAN_STATES = {
  drafting: 'Drafting',
  ready_for_review: 'Ready for review',
  approved: 'Approved',
  rejected: 'Rejected',
  revision_requested: 'Revision requested'
};
export const stateLabel = state => PLAN_STATES[state] ?? String(state ?? '');

export const REVIEW_ACTIONS = {approve: 'Approve', reject: 'Reject', request_revision: 'Request revision'};
export const actionLabel = action => REVIEW_ACTIONS[action] ?? String(action ?? '');

export const DRAFT_OUTCOMES = {
  completed: 'Completed',
  failed: 'Failed',
  stopped_at_cost_ceiling: 'Stopped at cost ceiling'
};
export const outcomeLabel = outcome => DRAFT_OUTCOMES[outcome] ?? String(outcome ?? '');

// What the controller accepts, by state (board/plans.rs):
// a draft may start from drafting, revision_requested or rejected;
// content and decisions only while ready_for_review; approved is terminal.
export const canDraft = state => state === 'drafting' || state === 'revision_requested' || state === 'rejected';
export const canEdit = state => state === 'ready_for_review';
export const canDecide = state => state === 'ready_for_review';

// Why content cannot be edited or decided in a state, in plain words ('' when it can).
export function lockReason(state) {
  switch (state) {
    case 'drafting': return 'The plan is drafting; the deliverable can be edited once the draft is ready for review.';
    case 'approved': return 'An approved plan is final.';
    case 'rejected': return 'A rejected plan is final; draft it again to revise it.';
    case 'revision_requested': return 'The plan waits for a new draft; draft it again to revise it.';
    default: return '';
  }
}

const bytes = text => new TextEncoder().encode(text).length;

// The create form, mirroring create_plan_artifact: a title of 1 to 512 bytes and a
// source prompt of 1 to 65536 bytes, both without NUL; the optional cost ceiling is a
// nonnegative USD amount (spending::valid). Returns '' when the form may be sent.
export function createProblem(title, sourcePrompt, ceiling) {
  const t = String(title ?? '').trim();
  if (!t) return 'Give the plan a title.';
  if (bytes(t) > 512 || t.includes('\0')) return 'Use a title of 1 to 512 bytes without NUL.';
  const p = String(sourcePrompt ?? '').trim();
  if (!p) return 'Give the planner a source prompt.';
  if (bytes(p) > 65_536 || p.includes('\0')) return 'Use a source prompt of 1 to 65536 bytes without NUL.';
  const c = limitProblem(ceiling);
  if (c) return `Cost ceiling: ${c.charAt(0).toLowerCase()}${c.slice(1)}`;
  return '';
}

// The decision comment, mirroring check_comment: reject and request_revision need a
// reason of 1 to 2048 bytes; approve may carry one of at most 2048 bytes.
export function decisionProblem(action, rationale) {
  const value = String(rationale ?? '').trim();
  const required = action === 'reject' || action === 'request_revision';
  if (required && !value) return 'Give a reason for this decision.';
  if (value && (bytes(value) > 2048 || value.includes('\0'))) return 'Use at most 2048 bytes for the reason.';
  return '';
}

// The cost ceiling payload: blank or null means "no ceiling", anything else the number.
export const ceilingPayload = ceiling => {
  const text = String(ceiling ?? '').trim();
  return text === '' ? null : Number(text);
};

// Honest spend text for one recorded spend snapshot (never invented numbers):
// no snapshot says so; unpriced calls lower the bound, priced calls give the total.
export function spendText(spend) {
  if (!spend || !Number.isFinite(spend.known_usd)) return 'No spend recorded yet.';
  const unpriced = Number(spend.unpriced_calls) || 0;
  if (unpriced > 0) return `At least ${usd(spend.known_usd)}; ${unpriced} ${unpriced === 1 ? 'call' : 'calls'} unpriced (no price on record).`;
  const priced = Number(spend.priced_calls) || 0;
  if (priced > 0) return `${usd(spend.known_usd)} across ${priced} ${priced === 1 ? 'call' : 'calls'}.`;
  return 'No priced calls recorded.';
}

// The per-run cost ceiling, or the honest "none" (the ceiling cannot change after creation).
export function ceilingText(ceiling) {
  if (ceiling == null || !Number.isFinite(ceiling)) return 'No cost ceiling set.';
  return `${usd(ceiling)} per draft run.`;
}

// A 409 from the optimistic-revision contract: the plan moved on since this panel last
// read it. The view then adopts the server copy instead of overwriting it.
export const isConflict = error => error?.status === 409;

// ---- Card-graph preview (final slice of t_91ba88ec) ----

// Generation needs an approved plan, mirroring generate_plan_cards in
// crates/harness/src/board/plans.rs ("Only an approved plan generates cards.").
// The controller still decides; this gate only keeps the panel honest.
export const canGenerate = state => state === 'approved';

// Adapt the GET /api/plans/{id}/card-graph payload to the input graphLayout consumes:
// one ghost card per proposed node, never a real board card. An edge {card, depends_on}
// reads "card depends on depends_on", so a node's dependencies are the depends_on values
// of the edges naming it. The synthetic created_at keeps step order inside a layout layer
// (graphLayout sorts same-priority nodes by created_at); generated cards all carry the
// neutral default priority, so nothing else orders them. Malformed nodes and edges are
// dropped; an edge whose target is not a node is kept for graphLayout's missing-node
// handling rather than hidden (the controller validates deps, so it should not happen).
export function cardGraphCards(graph) {
  const nodes = Array.isArray(graph?.nodes) ? graph.nodes : [];
  const edges = Array.isArray(graph?.edges) ? graph.edges : [];
  return nodes
    .filter(n => n && typeof n.id === 'string' && n.id)
    .map((n, i) => ({
      id: n.id,
      title: String(n.title ?? ''),
      status: String(n.status ?? 'draft'),
      priority: Number.isFinite(n.priority) ? n.priority : 0,
      created_at: new Date(i * 1000).toISOString(),
      dependencies: edges
        .filter(e => e && e.card === n.id && typeof e.depends_on === 'string' && e.depends_on)
        .map(e => e.depends_on)
    }));
}