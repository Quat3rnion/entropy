<script>
  import {leaveDrafts} from '../lib/unsaved.js';
  import {listDetail} from '../lib/listDetail.js';
  import StateArt from './StateArt.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import InfoNote from './InfoNote.svelte';
  import {onMount, tick, untrack} from 'svelte';
  import {atBottom} from '../lib/chatstream.js';
  import {pendingQueue} from '../lib/steering.js';
  import {detailPolls, detailChanged, unreadCount, newEntriesText, sameEntries} from '../lib/sessionFollow.js';
  import AcpPanel from './AcpPanel.svelte';
  import AcpPrompt from './AcpPrompt.svelte';
  import {acpContinuation} from '../lib/acp.js';
  import Tabs from './Tabs.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, need, submit, togglePin, toggleArchive, selectCard, refreshAgents, refreshStalled, cards, projectLabel, openProject} from '../lib/store.svelte.js';
  import UsageRing from './UsageRing.svelte';
  import ContextMeter from './ContextMeter.svelte';
  import {meterSpendingPath} from '../lib/spending.js';
  import UsageTiles from './UsageTiles.svelte';
  import Combo from './Combo.svelte';
  import Markdown from './Markdown.svelte';
  import AnswerText from './AnswerText.svelte';
  import HarnessNotice from './HarnessNotice.svelte';
  import ToolCallRow from './ToolCallRow.svelte';
  import CardToolApproval from './CardToolApproval.svelte';
  import {toolRecord} from '../lib/tool-text.js';
  import {parseApproval, parseToolEntry, shownRole} from '../lib/toolfmt.js';
  import SubagentBlock from './SubagentBlock.svelte';
  import {parseSubagentEntry} from '../lib/subagents.js';
  import InteractionCard from './InteractionCard.svelte';
  import {parseEntry as parseInteraction} from '../lib/interactions.js';
  import ZenToggle from './ZenToggle.svelte';
  import ZenWork from './ZenWork.svelte';
  import ChatDensityToggle from './ChatDensityToggle.svelte';
  import LineHead from './LineHead.svelte';
  import AttachmentList from './AttachmentList.svelte';
  import TransferredFiles from './TransferredFiles.svelte';
  import MessageRow from './MessageRow.svelte';
  import MessageCall from './MessageCall.svelte';
  import ChildCardBlock from './ChildCardBlock.svelte';
  import ConversationsView from './ConversationsView.svelte';
  import RunGuidance from './RunGuidance.svelte';
  import PendingQueue from './PendingQueue.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {parseMessageEntry, parseChildCard, pairMessages, messagesPath, readsById, isMessagingLine} from '../lib/messages.js';
  import {callImages, foldAttachments} from '../lib/images.js';
  import {runs as zenRuns, callStats, toolRuns} from '../lib/zen.js';
  import ToolGroup from './ToolGroup.svelte';
  import {api, post, enc, apiUrl, clockOffset, outcomeUnknown} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {relTime, clock, shortId, usageStats, pct, num, sessionLabel, sessionRows, splitInjections, redactText, liveSession, runOptions, recipientOptions, agentOptions} from '../lib/format.js';
  import {sessionSearchPath, searchProblem, searchCursor, SESSION_SEARCH_PAGE, RECONCILE_OUTCOMES, canReconcile, reconciledStatus, withStatus, UNKNOWN_HINT, nestSessions, groupSessions, projectFilterOptions, isReviewerSession, reclaimText, reclaimFormError, reclaimTargets, runsCut, RUNS_PAGE, RECLAIM_DEFAULT_SECS, RECLAIM_MAX_SECS, RECLAIM_MAX_LIMIT} from '../lib/sessions.js';
  import {stopReceiptMessage} from '../lib/stopReceipt.js';
  import StalledMark from './StalledMark.svelte';

  let top = $state('sessions'), scope = $state(ui.project ? 'project' : 'all');
  let list = $state(null), listErr = $state('');
  let transcript = $state(null), trErr = $state(''), usage = $state(null), usageErr = $state('');
  let trSource = $state(false), sctx = $state(undefined), sctxErr = $state('');
  let inj = $state(null), injErr = $state(''), traces = $state(null), traceErr = $state(''), traceOffset = 0, traceMoreBusy = $state(false);
  // 6.05: the tab list is a bounded summary page and a trace's events load only when its disclosure opens.
  // The session panel runs its own targeted, bounded lookup; a stale answer never lands on a new selection.
  let traceDetail = $state({}), traceDetailErr = $state({}), myTrace = $state(undefined), myTraceErr = $state(''), traceLookupTok = 0;
  let goal = $state(''), agent = $state(''), showNew = $state(false);
  let found = $state(null), foundErr = $state(''), rcErr = $state({id: '', msg: ''});
  let runs = $state(null), runsErr = $state(''), runLimit = $state(RUNS_PAGE), runsLimit = $state(RUNS_PAGE), runSel = $state(''), runScope = $state('project'), hbNote = $state('operator heartbeat'), reclaimSecs = $state(RECLAIM_DEFAULT_SECS), reclaimLimit = $state(2), reclaimed = $state(null), reclaimNote = $state('');
  let b = $state({recipients: [], body: ''}), receipts = $state(null);
  const sel = $derived((list ?? []).find(s => s.id === ui.session) ?? (found ?? []).find(s => s.id === ui.session));
  // The list poll replaces the session objects. Child panels get these values, so a poll does not restart them or clear typed text.
  const selId = $derived(sel?.id ?? ''), selProject = $derived(sel?.project ?? '');
  const live = liveSession;
  const reviewerSession = $derived(isReviewerSession(ui.session));
  const reconcileOutcomes = $derived(reviewerSession ? RECONCILE_OUTCOMES.filter(o => o !== 'completed') : RECONCILE_OUTCOMES);
  let q = $state(''), filter = $state('all');
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('sessions', () => {
    if (top !== 'sessions') return {tab: top};
    const session = sel?.project === ui.project ? sel : null;
    return {scope, filter, search: q, session: session?.id, title: session?.title, status: session?.status};
  });
  // M7.24/6.03: with scope "This project" the controller's goal and transcript search replaces the list;
  // otherwise the loaded list is filtered here. Controller search pages with an explicit continuation.
  const searchPath = $derived(scope === 'project' && ui.project ? sessionSearchPath(ui.project, q) : null);
  const searchNote = $derived(searchProblem(scope === 'project' ? ui.project : '', q));
  const rows = $derived(searchPath ? sessionRows(found, {filter, pinned: ui.pinned, archived: ui.archived}) : sessionRows(list, {q, filter, pinned: ui.pinned, archived: ui.archived}));
  // M7.36: with scope "All projects", a project filter and (by default) one collapsible group per project; subagent sessions nest under
  // their parent in both layouts. The grouped/flat choice is a browser preference (ui.sessionsGrouped).
  let projFilter = $state(''), collapsed = $state({});
  const allScope = $derived(scope === 'all');
  const filtered = $derived(allScope && projFilter ? rows.filter(r => r.s.project === projFilter) : rows);
  const nameOf = id => projectLabel(id);
  const grouped = $derived(allScope && ui.sessionsGrouped);
  const groups = $derived(grouped ? groupSessions(filtered, nameOf) : []);
  const flat = $derived(grouped ? [] : nestSessions(filtered));
  const projChoices = $derived(projectFilterOptions(ui.projects, list, nameOf));
  const toggleGroup = p => (collapsed = {...collapsed, [p]: !collapsed[p]});
  const recipChoices = $derived(recipientOptions({agents: ui.agents ?? [], global: ui.agentsGlobal, runs: runs ?? ui.runs ?? [], sessions: list ?? []}));
  const runChoices = $derived(runOptions(shownRuns, ui.board?.cards ?? []));
  const searchable = $derived(scope === 'project' && !!ui.project);
  let searchTok = 0;
  let foundCursor = $state(null), foundMore = $state(false), loadingMore = $state(false);
  async function runSearch(path, more = false) {
    const tok = ++searchTok;
    if (!more) { found = null; foundCursor = null; foundMore = false; }
    foundErr = ''; loadingMore = more;
    const url = more && foundCursor ? `${path}&cursor=${encodeURIComponent(foundCursor)}` : path;
    try {
      const r = await api(url);
      if (tok !== searchTok) return;
      found = more ? [...(found ?? []), ...r] : r;
      foundCursor = searchCursor(r);
      foundMore = r.length === SESSION_SEARCH_PAGE;
    } catch (e) { if (tok === searchTok) foundErr = e.message; }
    finally { if (tok === searchTok) loadingMore = false; }
  }
  $effect(() => { const path = searchPath; searchTok++; found = null; foundCursor = null; foundMore = false; foundErr = ''; if (!path) return; const t = setTimeout(() => runSearch(path), 250); return () => clearTimeout(t); });
  const clearSearch = () => { q = ''; document.getElementById('sess-q')?.focus(); };
  const queued = $derived(splitInjections(inj));
  const archivedCount = $derived((list ?? []).filter(s => ui.archived.includes(s.id)).length);
  const pinnedCount = $derived((list ?? []).filter(s => ui.pinned.includes(s.id) && !ui.archived.includes(s.id)).length);
  const stats = $derived(usageStats(usage));
  const cardIds = $derived(new Set((ui.board?.cards ?? []).map(c => c.id)));
  // The controller refuses a threshold that is not a whole number from 1 to its bound; the form says so
  // before the request goes out instead of sending 0, a fraction or an overflowing value.
  const reclaimErr = $derived(reclaimFormError(reclaimSecs, reclaimLimit));
  // The form follows the scope of the list above it and shows each run that it will mark.
  const runProject = $derived(runScope === 'all' ? '' : ui.project);
  const stale = $derived(reclaimErr ? [] : reclaimTargets(shownRuns, reclaimSecs, ui.now + runClock));
  const reclaimNeed = $derived(need('POST', '/runs/reclaim'));
  const canReclaim = $derived(!ui.busy && !reclaimNeed && !reclaimErr && stale.length > 0);
  const openRunCard = id => { ui.view = 'board'; if (ui.view === 'board') selectCard(id, 'overview'); };
  const cardTitle = id => ui.board?.cards.find(c => c.id === id)?.title ?? shortId(id);
  const shownRuns = $derived((runs ?? []).filter(r => !runProject || cardIds.has(r.card_id)));
  const runsShort = $derived(runsCut(runs, runsLimit)), runsMore = $derived(runLimit !== runsLimit && !runsErr);
  // The selected run is resolved inside the shown list: after a project switch a run of another project
  // stays selected in no list and can receive no heartbeat or terminal action.
  const run = $derived(shownRuns.find(r => r.id === runSel) ?? null);

  const loadList = polledRead(async () => {
    try { list = await api('/sessions' + (scope === 'project' && ui.project ? `?project=${enc(ui.project)}` : '')); listErr = ''; }
    catch (e) { listErr = e.message; }
  });
  const loadTranscript = polledRead(async () => {
    const id = ui.session; if (!id) return;
    try { const t = await api(`/sessions/${enc(id)}/transcript`); if (id === ui.session) { if (!sameEntries(transcript, t)) transcript = t; trErr = ''; } }
    catch (e) { if (id === ui.session) trErr = e.message; }
  });
  async function loadUsage() {
    const id = ui.session; usage = null; usageErr = ''; if (!id) return;
    try { const u = await api(`/usage?session=${enc(id)}`); if (id === ui.session) usage = u; } catch (e) { usageErr = e.message; }
  }
  // M7.27: context occupancy of the selected session (chat sessions record it), one read per selection, never per row.
  async function loadSessCtx() {
    const id = ui.session; sctx = undefined; sctxErr = ''; if (!id) return;
    try { const r = await api(`/context?session=${enc(id)}`); if (id === ui.session) sctx = r; } catch (e) { if (id === ui.session) sctxErr = e.message; }
  }
  const loadInj = polledRead(async () => {
    const id = ui.session; if (!id) { inj = null; return; }
    try { const r = await api(`/sessions/${enc(id)}/injections`); if (id === ui.session) { inj = r; injErr = ''; } }
    catch (e) { if (id === ui.session) injErr = e.message; }
  });
  // The controller compares heartbeats with its own clock, so the reclaim list uses that clock too.
  let runClock = $state(0);
  const loadRuns = polledRead(async () => {
    // The stalled list marks the runs that stopped sending heartbeats; it is read again with the runs.
    const stalled = ui.project && refreshStalled(), limit = runLimit;
    try { let ahead = 0; const r = await api(`/runs?finished=${limit}`, {onresponse: res => { ahead = clockOffset(res.headers.get('Date')); }}); if (limit === runLimit) { runs = r; runClock = ahead; runsLimit = limit; runsErr = ''; } } catch (e) { runsErr = e.message; }
    await stalled;
  });
  // The heading takes the focus when the last page removes the button.
  async function moreRuns() { runLimit = runsLimit + RUNS_PAGE; await loadRuns(); await tick(); if (!runsShort) document.getElementById('rn-h')?.focus(); }
  async function loadTraces() {
    traceOffset = 0; traceDetail = {}; traceDetailErr = {};
    try { traces = await api('/traces/summaries?limit=50&offset=0'); traceOffset = traces.sessions.length; traceErr = ''; }
    catch (e) { traceErr = e.message; }
  }
  async function loadMoreTraces() {
    if (!traces || traceMoreBusy) return;
    traceMoreBusy = true;
    try {
      const next = await api(`/traces/summaries?limit=${traces.limit}&offset=${traceOffset}`);
      traceOffset += next.sessions.length;
      traces = {...traces, sessions: [...traces.sessions, ...next.sessions]};
      traceErr = '';
    } catch (e) { traceErr = e.message; } finally { traceMoreBusy = false; }
  }
  async function readTraceDetail(id) {
    try { const t = await api(`/traces/${enc(id)}`); traceDetail = {...traceDetail, [id]: t}; }
    catch (e) { traceDetailErr = {...traceDetailErr, [id]: e.message}; }
  }
  async function openTraceDetail(id) {
    if (traceDetail[id] || traceDetailErr[id]) return;
    await readTraceDetail(id);
  }
  function retryTraceDetail(id) { traceDetailErr = {...traceDetailErr, [id]: ''}; openTraceDetail(id); }
  async function loadMyTrace(id) {
    const tok = ++traceLookupTok; myTrace = undefined; myTraceErr = '';
    try {
      const r = await api(`/traces/summaries?session=${enc(id)}`);
      if (tok === traceLookupTok) myTrace = r.sessions[0] ?? null;
    } catch (e) { if (tok === traceLookupTok) myTraceErr = e.message; }
  }
  $effect(() => { scope; ui.project; loadList(); });
  $effect(() => { ui.session; rcErr = {id: '', msg: ''}; transcript = null; trErr = ''; inj = null; injErr = ''; follow = true; seen = 0; loadTranscript(); loadUsage(); loadInj(); loadSessCtx(); });
  $effect(() => { if (top === 'runs') loadRuns(); });
  $effect(() => { if (top === 'traces') loadTraces(); });
  $effect(() => { const id = ui.session, t = top; if (t === 'sessions' && id) loadMyTrace(id); else { traceLookupTok++; myTrace = undefined; myTraceErr = ''; } });
  // 3.06: the list poll carries every session's status and updated_at. Only a live session polls the detail panels on screen; a finished
  // one is read again on Refresh, or once when its summary changes (the run ended, was resumed or reconciled, or wrote after it ended).
  onMount(() => {
    refreshAgents();
    const t = setInterval(() => {
      if (document.hidden) return;
      loadList.tick();
      const p = detailPolls({session: sel, view: top, tab: sTab});
      if (p.injections) loadInj.tick();
      if (p.transcript) loadTranscript.tick();
      if (top === 'runs') loadRuns.tick();
    }, 3000);
    return () => clearInterval(t);
  });
  let lastSummary = null, refreshing = $state(false);
  $effect(() => {
    const next = sel ? {id: sel.id, status: sel.status, updated_at: sel.updated_at} : null;
    if (detailChanged(lastSummary, next)) untrack(() => { loadTranscript(); loadInj(); });
    lastSummary = next;
  });
  async function refreshDetail() {
    if (refreshing) return;
    refreshing = true;
    try { await Promise.all([loadTranscript(), loadInj()]); } finally { refreshing = false; }
  }

  // 2.10: the transcript follows new entries only while the reader is at its end. Scrolled up, new entries never move the transcript or the
  // page; Jump to latest counts them and returns to the end.
  let trEl = $state(), follow = $state(true), seen = $state(0);
  const unread = $derived(follow ? 0 : unreadCount(transcript?.length, seen));
  function toEnd() { if (!trEl) return; trEl.scrollTop = trEl.scrollHeight; seen = transcript?.length ?? 0; }
  function onTrScroll() { follow = atBottom(trEl); if (follow) seen = transcript?.length ?? 0; }
  $effect(() => { transcript?.length; const el = trEl; if (el && untrack(() => follow)) tick().then(() => { if (el === trEl && follow) toEnd(); }); });
  function jumpLatest() { follow = true; toEnd(); trEl?.focus({preventScroll: true}); }

  // Reconcile resolves an unknown session to an outcome the operator confirmed. The badge follows the controller's answer, not the button pressed.
  // 2.02: on a narrow screen the detail stacks under the long list. Opening a row moves focus to the detail heading; Back returns to the row.
  const nav = listDetail();
  let listPanel = $state(), revealedFor = $state('');
  async function openSession(id, opener) {
    ui.session = id;
    const ok = await nav.reveal({list: listPanel, detail: () => document.getElementById('sd-h')?.closest('section'), opener,
      selector: `[data-session-row="${CSS.escape(id)}"] > .rowbtn`, show: tick});
    revealedFor = ok && ui.session === id ? id : '';
  }
  function backToSessions() { revealedFor = ''; nav.back(); }
  const reconcile = outcome => { const id = ui.session; rcErr = {id: '', msg: ''}; let reconcileReceipt = null; return submit(async () => {
    try {
      const receipt = await post(`/sessions/${enc(id)}/reconcile`, {status: outcome});
      const st = reconciledStatus(receipt);
      if (!st) throw new Error('The controller accepted the request but named no outcome. Reload the list to read the session status.');
      list = withStatus(list, id, st); found = withStatus(found, id, st);
      reconcileReceipt = receipt;
    } catch (e) { rcErr = {id, msg: e.message}; if (outcomeUnknown(e)) await loadList(); throw e; }
  }, () => stopReceiptMessage(reconcileReceipt ?? {}, `Session reconciled as ${outcome}.`), id); };
  const stop = () => submit(async () => {
    const receipt = await post(`/sessions/${enc(ui.session)}/inject`, {kind: 'stop'});
    await loadList();
    return receipt;
  }, receipt => stopReceiptMessage(receipt, 'Session stopped.'), ui.session, {concurrent: true});
  const create = () => submit(async () => {
    const s = await post('/sessions', {agent, project: ui.project, goal: goal.trim()});
    goal = ''; agent = ''; showNew = false; ui.session = s.id; await loadList();
  }, 'Session created.');
  const heartbeat = () => submit(async () => { await post(`/runs/${enc(run.id)}/heartbeat`, {note: hbNote}); await loadRuns(); }, 'Heartbeat recorded.');
  const terminal = kind => submit(async () => { await post(`/runs/${enc(run.id)}/terminal`, {kind}); await loadRuns(); }, `Run marked ${kind}.`);
  async function reclaim() {
    if (!canReclaim) return;
    const agreed = new Set(stale.map(r => r.id)), project = runProject;
    reclaimed = null; reclaimNote = '';
    await loadRuns();
    if (runsErr) { reclaimNote = 'The runs could not be read again, so nothing was marked. Try again.'; return; }
    // Two seconds more: the header has whole seconds, and the request itself takes time.
    if (project !== runProject || reclaimTargets(shownRuns, reclaimSecs, Date.now() + runClock + 2000).some(r => !agreed.has(r.id))) { reclaimNote = 'The matching runs changed, so nothing was marked. Check the list, then select Reclaim again.'; return; }
    await submit(async () => { reclaimed = await post('/runs/reclaim', {timeout_secs: Number(reclaimSecs), failure_limit: Number(reclaimLimit), ...(project && {project_id: project})}); }, 'Reclaim finished.');
    await Promise.all([loadRuns(), loadList()]);
  }
  // The same sender name the Conversations view uses: the signed-in principal, or operator without auth.
  const sender = $derived(ui.auth?.principal?.name || 'operator');
  const broadcast = () => submit(async () => {
    receipts = await post('/messages/broadcast', {sender, channel: 'broadcast', project: ui.project, body: b.body, recipients: [...b.recipients]});
    b.body = ''; b.recipients = [];
  }, 'Broadcast sent.');
  // JSON output is pretty-printed for reading only in the Rendered view, and only when no number would change: JSON.stringify(JSON.parse(x))
  // rounds integers above 2^53 (large ids). Source mode and such payloads show the redacted original text unchanged.
  function entryJson(t) {
    const s = t.trim(); if (!/^[{[]/.test(s) || /(?<![\w.])-?\d{16,}(?![\w.])/.test(s)) return null;
    try { return JSON.stringify(JSON.parse(s), null, 2); } catch { return null; }
  }
  const outcome = t => String(t.status).toLowerCase();
  const topTabs = [{id: 'sessions', label: 'Sessions'}, {id: 'acp', label: 'ACP'}, {id: 'traces', label: 'Traces'}, {id: 'runs', label: 'Runs'}, {id: 'broadcast', label: 'Broadcast'}];
  const continuation = $derived(acpContinuation(sel?.status, transcript));
  async function openAcp(id) {
    // Detail resolves from the complete scoped list, not the visible search
    // results. A new ACP session need not replace the operator's filters.
    ui.session = id; top = 'sessions'; sTab = 'transcript';
    await Promise.all([loadList(), loadTranscript()]);
    await tick();
    if (ui.session === id) document.getElementById('sd-h')?.focus();
  }
  // M773: a subagent's session is read-only for messages; it links to its parent.
  const parentOf = $derived(sel?.parent_id || '');
  const stopNeed = $derived(need('POST', '/sessions/id/inject'));
  const isSubEntry = t => t?.role === 'subagent' && !!parseSubagentEntry(t.text);
  // M775: a message entry next to the agent_message call that made it joins that call (t.messages); the rest stand alone.
  function shown(list) {
    const l = foldAttachments(list);
    const {byCall, paired} = pairMessages(l, e => (e?.role === 'tool' ? parseToolEntry(e.text) : null), e => (e?.role === 'message' ? parseMessageEntry(e.text) : null));
    return l.flatMap((e, k) => (paired.has(k) ? [] : byCall.has(k) ? [{...e, messages: byCall.get(k)}] : [e]));
  }
  const isMsgEntry = t => t?.role === 'message' && !!parseMessageEntry(t.text);
  const entryCall = t => (isSubEntry(t) ? parseSubagentEntry(t.text) : isMsgEntry(t) ? parseMessageEntry(t.text) : t.messages ? {...parseToolEntry(t.text), messages: t.messages} : parseToolEntry(t.text));
  // M775: the detail shows the transcript or the session's conversations.
  let sTab = $state('transcript');
  const sTabs = [{id: 'transcript', label: 'Transcript'}, {id: 'conversations', label: 'Conversations'}];
  let sReads = $state(null);
  const sMsgCount = $derived((transcript ?? []).filter(e => e?.role === 'message').length);
  $effect(() => {
    const id = ui.session, p = sel?.project || ui.project, n = sMsgCount;
    if (!id || !p || !n) { sReads = null; return; }
    let active = true;
    api(messagesPath({project: p, session: id})).then(r => { if (active) sReads = readsById(r); }).catch(() => { if (active) sReads = null; });
    return () => { active = false; };
  });
</script>

{#snippet srow(r)}
  {@const label = sessionLabel(r.s)}
  <li class="rowitem" class:on={ui.session === r.s.id} class:sub-child={r.depth > 0} style={r.depth > 0 ? `--depth:${r.depth}` : undefined} data-session-row={r.s.id} data-depth={r.depth}>
    <button class="rowbtn" aria-pressed={ui.session === r.s.id} onclick={e => openSession(r.s.id, e.currentTarget)}>
      <span class="grow"><span class="title truncate block">{#if r.pinned}<span class="pinmark" title="Pinned in this browser">Pinned</span>{' '}{/if}{#if r.subagent}<span class="badge plain" data-subagent-badge>subagent</span>{' '}{/if}{label}</span>
        <span class="sub truncate">{r.s.agent} | {r.s.project ? nameOf(r.s.project) : 'no project'} | {relTime(r.s.updated_at, ui.now)}{#if r.children} | {r.children} {r.children === 1 ? 'subagent' : 'subagents'}{/if}</span>
        {#if canReconcile(r.s)}<span class="sub warn-t" data-unknown-sub>Outcome unknown: open it to reconcile.</span>{/if}</span>
      <span class="badge" data-session={r.s.status} title={canReconcile(r.s) ? UNKNOWN_HINT : null}><span class="shape" aria-hidden="true"></span>{r.s.status}</span>
    </button>
    <details class="session-actions">
      <summary class="btn small ghost" aria-label="Actions for session {label}">Actions</summary>
      <span class="acts">
      {#if !r.archived}<button class="btn small ghost pin" aria-pressed={r.pinned} aria-label="{r.pinned ? 'Unpin' : 'Pin'} session {label}" title="Saved in this browser only" onclick={() => togglePin(r.s.id)}>{r.pinned ? 'Unpin' : 'Pin'}</button>{/if}
      <button class="btn small ghost" aria-label="{r.archived ? 'Restore' : 'Archive'} session {label}" title="Saved in this browser only" onclick={() => toggleArchive(r.s.id)}>{r.archived ? 'Restore' : 'Archive'}</button>
      </span>
    </details>
  </li>
{/snippet}

{#snippet entry(t, zen)}
  {#if t.role === 'harness_notice'}
    <li data-role={t.role}><HarnessNotice record={t.text} at={t.at} /></li>
  {:else if t.role === 'tool_approval' && !trSource && parseApproval(t.text)}
    <li data-role={t.role}><CardToolApproval part={parseApproval(t.text)} readOnly={t.reverted} /></li>
  {:else}
  {@const role = shownRole(t.role)}{@const j = trSource ? null : entryJson(t.text)}{@const wide = !trSource && /^\s*[{[]/.test(t.text) && j === null && /(?<![\w.])-?\d{16,}(?![\w.])/.test(t.text)}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <li data-role={role}>{#if ui.chatDensity === 'compact'}<LineHead {role} at={t.at} {zen} />{:else}<div class="between"><b title={zen ? clock(t.at) : undefined}>{role}</b>{#if zen}<time class="sr" datetime={t.at}>{clock(t.at)}</time>{:else}<time class="faint xs" datetime={t.at} title={clock(t.at)}>{relTime(t.at, ui.now)}</time>{/if}</div>{/if}
      {#if ['steer', 'queued', 'forge_event'].includes(t.role)}<span class="badge plain" data-delivered>delivered</span>{/if}
      {#if t.role === 'assistant_interrupted'}<span class="badge" data-tone="warn" data-interrupted>interrupted</span>{/if}
      {#if isSubEntry(t) && !trSource}<SubagentBlock part={parseSubagentEntry(t.text)} cardTitle={id => cards().find(c => c.id === id)?.title ?? ''} />
      {:else if isMsgEntry(t) && !trSource}{@const m = parseMessageEntry(t.text)}<MessageRow msg={m} readBy={sReads?.get(m.id)} />
      {:else if t.role === 'tool' && isMessagingLine(entryCall(t)) && !trSource}<MessageCall call={entryCall(t)} reads={sReads} />
      {:else if t.role === 'child_card' && !trSource && parseChildCard(t.text)}<ChildCardBlock child={parseChildCard(t.text)} />
      {:else if t.role === 'tool' && !trSource}<ToolCallRow call={parseToolEntry(t.text)} cardTitle={id => cards().find(c => c.id === id)?.title ?? ''} />
      {:else if t.role === 'tool'}<Markdown text={toolRecord(redactText(t.text))} redact={false} source label="Tool record with visible control escapes" />
      {:else if t.role === 'interaction' && !trSource && parseInteraction(t.text)}<InteractionCard id={parseInteraction(t.text).id} />
      {:else if t.role === 'forge_event'}<p class="pre-wrap wrap-any">{redactText(t.text)}</p>
      {:else if j}<details class="disclosure"><summary>Structured payload ({t.text.length} chars)</summary><div class="dbody"><pre>{redactText(j)}</pre></div></details>{:else if wide}<p class="hint xs">Shown exactly as sent: this JSON holds integers too large to be reformatted without changing them.</p><pre class="md-plain" tabindex="0" aria-label="{role} message, original text">{redactText(t.text)}</pre>{:else if t.text || !t.attachments?.length}{#if role === 'assistant' && !trSource}<AnswerText text={t.text} label="assistant message" />{:else}<Markdown text={t.text} source={trSource} label="{role} message" />{/if}{/if}{#if t.attachments?.length && !trSource}<AttachmentList ids={t.attachments} />{/if}</li>
  {/if}
{/snippet}


<div class="stack">
  <Tabs tabs={topTabs} bind:value={() => top, value => { if (value !== top && leaveDrafts('session')) top = value; }} label="Session tools" idPrefix="st" />
  <div id="st-panel" role="tabpanel" aria-labelledby="st-{top}" tabindex="-1" class="stack">

  {#if top === 'acp'}
    <AcpPanel onstart={openAcp} />
  {:else if top === 'sessions'}
    <div class="grid-2 wide-r">
      <section class="panel" aria-labelledby="sl-h" bind:this={listPanel}>
        <header><span class="cluster"><h2 id="sl-h">Sessions {#if list}<span class="count" data-sessions-count>{filtered.length}</span>{/if}</h2><InfoNote topic="sessions" data-sessions-note>A session records an agent, its goal, its transcript and its status. <b>unknown</b> means the controller could not confirm how the session ended; it is not a success. Open the session and reconcile it to record the outcome. This page reads the list again every 3 seconds.</InfoNote></span>
          <div class="cluster">
            <label class="sel"><span class="sr">Scope</span><select bind:value={scope}><option value="all">All projects</option><option value="project" disabled={!ui.project}>This project</option></select></label>
            <button class="btn small" aria-expanded={showNew} onclick={() => (showNew = !showNew)}>New session</button></div></header>
        {#if showNew}
          <form class="body form" onsubmit={e => { e.preventDefault(); create(); }} style="border-bottom:1px solid var(--line-soft)">
            <Combo label="Agent" bind:value={agent} options={agentOptions(ui.agents, ui.agentsGlobal)} loading={ui.agents === null && !ui.agentsError} error={ui.agentsError}
              empty="No agent is defined. Define one in Control Center > Agents first." placeholder="Search defined agents" />
            <label class="field"><span>Goal</span><input required bind:value={goal}></label>
            <p class="hint">Project: {ui.project ? nameOf(ui.project) : 'none (a project is recommended)'}. This records a session; it does not start a worker by itself.</p>
            <div><button class="btn primary" disabled={ui.busy || !goal.trim() || !agent}>Create session</button></div>
          </form>
        {/if}
        <div class="toolbar">
          <div class="sess-search">
            <label class="search"><span class="sr">Search sessions</span><input id="sess-q" type="search" bind:value={q} placeholder={searchable ? 'Search titles, goals and transcripts' : 'Search title, goal, agent, id, status'} autocomplete="off" aria-describedby="sess-q-hint"></label>
            {#if q}<button type="button" class="btn small" onclick={clearSearch}>Clear search</button>{/if}
          </div>
          <div class="seg scroll" role="group" aria-label="Session filter">
            <button aria-pressed={filter === 'all'} onclick={() => (filter = 'all')}>All</button>
            <button aria-pressed={filter === 'live'} onclick={() => (filter = 'live')}>Live</button>
            <button aria-pressed={filter === 'pinned'} onclick={() => (filter = 'pinned')}>Pinned<span class="count">{pinnedCount}</span></button>
            <button aria-pressed={filter === 'archived'} onclick={() => (filter = 'archived')}>Archived<span class="count">{archivedCount}</span></button>
          </div>
          {#if allScope}<div class="sess-tools" data-sess-tools>
            <Combo label="Project filter" bind:value={projFilter} options={projChoices} clearable loading={list === null && !listErr} error={listErr && !projChoices.length ? listErr : ''}
              empty="No project is known yet." placeholder="All projects" fallback={projFilter ? nameOf(projFilter) : ''} />
            <div class="field"><span id="sess-layout-l" class="xs muted">Layout</span><div class="seg" role="group" aria-labelledby="sess-layout-l" data-sess-layout>
              <button type="button" aria-pressed={ui.sessionsGrouped} onclick={() => (ui.sessionsGrouped = true)}>By project</button>
              <button type="button" aria-pressed={!ui.sessionsGrouped} onclick={() => (ui.sessionsGrouped = false)}>Flat</button></div></div>
          </div>{/if}
          <p id="sess-q-hint" class="hint xs" class:warn-t={!!searchNote} style="flex-basis:100%" data-search-hint aria-live="polite">{#if searchPath}Showing the controller's matches in goals and transcripts, including session titles. % matches any run of characters and _ matches one; clear the search to see every session.{:else if searchNote}{searchNote}{:else if searchable}Typing searches goals and transcripts of this project, including session titles. % and _ are wildcards.{:else}Choose scope "This project" to search transcripts too.{/if}</p>
          <p class="faint xs" style="flex-basis:100%">Pin and archive marks are saved in this browser only. The controller has no pin or archive endpoint, so the sessions themselves do not change.</p>
        </div>
        {#if listErr}<p class="note bad" role="alert" style="margin:var(--s-3)">{listErr}</p>{/if}
        {#if searchPath && foundErr}
          <div class="body" data-search-error><div class="note bad" role="alert"><p>Search failed: {foundErr}</p><button type="button" class="btn small" onclick={() => runSearch(searchPath)}>Retry search</button></div></div>
        {:else if searchPath && !found}<div class="body"><p class="hint" role="status">Searching goals and transcripts...</p></div>
        {:else if searchPath && !found.length}
          <div class="body"><div class="empty left" data-search-empty><StateArt name="search" /><h3>No sessions match</h3><p>No title, goal or transcript in this project contains "{q.trim()}". Change the text, or clear the search to see every session.</p></div></div>
        {:else if searchPath && !rows.length}
          <div class="body"><div class="empty left" data-search-empty><StateArt name="search" /><h3>No sessions match this filter</h3><p>{found.length} {found.length === 1 ? 'session matches' : 'sessions match'} the search, but the {filter} filter hides {found.length === 1 ? 'it' : 'them'}. Choose All.</p></div></div>
        {:else}
        <div class="body flush">
          {#if !list && !searchPath}
            {#if !listErr}<PanelSkeleton label="Loading sessions..." />{/if}
          {:else if !searchPath && !list.length}<div class="empty"><StateArt name="sessions" /><h3>No sessions</h3><p>Sessions appear here when an agent run is recorded.</p></div>
          {:else if !rows.length}<div class="empty"><StateArt name="search" /><h3>No session matches</h3><p>Change the search or the filter.</p></div>
          {:else}
            {#if !filtered.length}<div class="empty"><StateArt name="search" /><h3>No session in this project</h3><p>{projFilter ? `No session of ${nameOf(projFilter)} matches.` : ''} Clear the project filter or change the search.</p></div>
            {:else if grouped}
              <div class="sess-groups" data-sess-groups>
                {#each groups as g (g.project)}
                  {@const open = !collapsed[g.project]}
                  <section class="sg-group" data-sess-group={g.project}>
                    <h3 style="margin:0;font-size:inherit"><button type="button" class="sg-head" aria-expanded={open} aria-controls="sg-{g.project || 'none'}" onclick={() => toggleGroup(g.project)}>
                      <span class="sg-caret" aria-hidden="true">{open ? '▾' : '▸'}</span><span class="sg-name">{g.project ? g.name || shortId(g.project) : 'No project'}</span>
                      <span class="sg-counts" data-sg-counts>
                        {#if g.counts.running}<span class="badge" data-session="running"><span class="shape" aria-hidden="true"></span>{g.counts.running} running</span>{/if}
                        {#if g.counts.unknown}<span class="badge" data-session="unknown"><span class="shape" aria-hidden="true"></span>{g.counts.unknown} unknown</span>{/if}
                        <span class="badge plain">{g.counts.total} total</span></span></button></h3>
                    {#if open}<ul class="rows" id="sg-{g.project || 'none'}" aria-label="Sessions in {g.project ? g.name || shortId(g.project) : 'no project'}">{#each g.rows as r (r.s.id)}{@render srow(r)}{/each}</ul>{/if}
                  </section>
                {/each}
              </div>
            {:else}
              <ul class="rows" aria-label="Sessions">{#each flat as r (r.s.id)}{@render srow(r)}{/each}</ul>
            {/if}
          {/if}
        </div>
        {#if searchPath && foundMore}
          <div class="body" data-search-more><button type="button" class="btn small" disabled={loadingMore} onclick={() => runSearch(searchPath, true)}>{loadingMore ? 'Loading more…' : `Load ${SESSION_SEARCH_PAGE} more matches`}</button></div>
        {/if}
        {/if}
      </section>

      <div class="stack">
        {#if !sel}
          <section class="panel"><div class="empty left"><p>{ui.session ? 'That session is not in this list. Change scope, search or filter, or select another.' : 'Select a session to read its transcript and send messages.'}</p></div></section>
        {:else}
          <section class="panel" aria-labelledby="sd-h">
            <header>
              <div class="usage-cue">
                <UsageRing share={usage ? stats?.cacheShare : null} />
                <div style="min-width:0"><h2 id="sd-h" tabindex="-1" class="truncate">{sessionLabel(sel)}</h2>
                  <p class="sub">{sel.agent} | <code>{shortId(sel.id)}</code> | started {relTime(sel.created_at, ui.now)} | updated {relTime(sel.updated_at, ui.now)}</p></div>
              </div>
              <span class="cluster">
                {#if !parentOf && sel.project}<button type="button" class="btn small" data-open-in-chat onclick={() => { ui.chatOpenSession = sel.id; if (sel.project !== ui.project) openProject(sel.project); ui.view = 'chat'; }}>Open in Chat</button>{/if}
                <span class="badge" data-session={sel.status} data-detail-status title={canReconcile(sel) ? UNKNOWN_HINT : null}><span class="shape" aria-hidden="true"></span>{sel.status}</span>
                {#if revealedFor === sel.id}<button type="button" class="btn small" data-detail-back onclick={backToSessions}>Back to sessions</button>{/if}</span>
            </header>
            <div class="body">
              {#if sel.title && sel.goal && sel.goal !== sel.title}<p class="wrap-any"><b>Goal:</b> {sel.goal}</p>{/if}
              {#if parentOf}<div class="note info slim cluster" role="status" data-child-session>Subagent transcript: read-only. Guide the subagent here while it runs.
                <button type="button" class="btn small" data-open-parent onclick={() => (ui.session = parentOf)}>Open the parent session</button>
                <button type="button" class="btn small" data-open-parent-chat onclick={() => { ui.chatOpenSession = parentOf; if (sel.project !== ui.project) openProject(sel.project); ui.view = 'chat'; }}>Open the parent chat</button></div>{/if}
              {#if canReconcile(sel)}<p class="note warn" role="status" data-unknown-note><b>Outcome unknown.</b> {UNKNOWN_HINT} Choose the outcome you confirmed from the logs, the worktree or the card; the controller does not guess it.</p>{/if}
              <p class="small muted">{#if usage && usage.records}Ring: cache read share {pct(stats.cacheShare)}. Input {num(usage.input_tokens)} | output {num(usage.output_tokens)} tokens. The API reports no context window size, so this is not a "context used" gauge.{:else if usage}The ring shows n/a until usage is recorded.{:else if usageErr}Usage unavailable: {usageErr}{:else}Loading usage...{/if}</p>
              {#if reviewerSession}<p class="note info slim" role="status">Reviewer session: read-only transcript.</p>
              {:else}<div class="cluster">
                <ConfirmButton label="Stop session" confirmLabel="Confirm stop" disabled={!live(sel) || !!stopNeed} onconfirm={stop} />
                <RoleNeed need={stopNeed} what="Stop the session" />
                {#if continuation === 'unsupported'}<span class="hint">This ACP agent does not support resuming. Start a new session in ACP.</span>
                {:else if !live(sel) && !continuation}<span class="faint small">This session is {sel.status}; it cannot take new messages.</span>{/if}
              </div>{/if}
              {#if canReconcile(sel)}
                <div class="reconcile" data-reconcile>
                  <span class="muted small" id="rc-l">Reconcile as</span>
                  <div class="cluster" role="group" aria-labelledby="rc-l">
                    {#each reconcileOutcomes as o (o)}<ConfirmButton small label={o} confirmLabel="Confirm {o}" danger={false} disabled={ui.busy} onconfirm={() => reconcile(o)} />{/each}
                  </div>
                </div>
              {/if}
              {#if rcErr.msg && rcErr.id === sel.id}<p class="note {outcomeUnknown(rcErr.msg) ? 'warn' : 'bad'}" role="alert" data-row-error>{outcomeUnknown(rcErr.msg) ? 'Result not known.' : 'Reconcile failed:'} {rcErr.msg}</p>{/if}
            </div>
          </section>

          <div class="toolbar sd-tabs"><Tabs tabs={sTabs} bind:value={() => sTab, value => { if (value !== sTab && leaveDrafts('session')) sTab = value; }} label="Session detail" idPrefix="sdt" /></div>
          <div id="sdt-panel" role="tabpanel" aria-labelledby="sdt-{sTab}" tabindex="-1" class="stack">
          {#if sTab === 'conversations'}
            {#key sel.id}<ConversationsView project={selProject || ui.project} session={selId} />{/key}
          {:else}
          <section class="panel" aria-labelledby="tr-h">
            <header><h2 id="tr-h">Transcript</h2>
              <div class="seg small" role="group" aria-label="Transcript view"><button aria-pressed={!trSource} onclick={() => (trSource = false)}>Rendered</button><button aria-pressed={trSource} onclick={() => (trSource = true)}>Source</button></div>
              <ChatDensityToggle />
              <ZenToggle note={false} />
              <button type="button" class="btn small" data-tr-refresh aria-busy={refreshing} onclick={refreshDetail}>{refreshing ? 'Refreshing...' : 'Refresh transcript'}</button>
              <span class="faint small" data-tr-hint>{#if live(sel)}Live: read again every 3 seconds.{:else}This session is {sel.status}: read once. Refresh reads it again.{/if} Markdown is rendered safely; secrets are redacted.</span></header>
            <div class="body flush">
              {#if trErr}<p class="note bad" role="alert" style="margin:var(--s-3)">{trErr}</p>{/if}
              {#if !transcript}
                {#if !trErr}<PanelSkeleton label="Loading transcript..." />{/if}
              {:else if !transcript.length}<p class="hint" style="padding:var(--s-4)">The transcript is empty.</p>
              {:else}
                <div class="tr-wrap">
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <ol class="transcript" aria-label="Transcript" tabindex="0" bind:this={trEl} onscroll={onTrScroll} data-chat-density={ui.chatDensity === 'compact' ? 'compact' : undefined}>
                  {#if ui.zen && !trSource}
                    {#each zenRuns(shown(transcript), x => x.role === 'tool' || isSubEntry(x) || isMsgEntry(x)) as g (g.key)}
                      {#if g.work}{@const calls = g.items.map(x => entryCall(x.item))}<li data-role="tool" data-zen-group><ZenWork stats={callStats(calls)} images={callImages(calls.filter(c => c.kind !== 'subagent' && c.kind !== 'message'))}>{#each calls as c, k (k)}{#if c.kind === 'subagent'}<SubagentBlock part={c} cardTitle={id => cards().find(c => c.id === id)?.title ?? ''} />{:else if c.kind === 'message'}<MessageRow msg={c} readBy={sReads?.get(c.id)} />{:else if isMessagingLine(c)}<MessageCall call={c} reads={sReads} />{:else}<ToolCallRow call={c} cardTitle={id => cards().find(c => c.id === id)?.title ?? ''} />{/if}{/each}</ZenWork></li>
                      {:else}{@render entry(g.item, true)}{/if}
                    {/each}
                  {:else if trSource}
                    {#each transcript as t, i (i)}{@render entry(t, false)}{/each}
                  {:else}
                    {#each toolRuns(shown(transcript), t => t.role === 'tool' && entryCall(t)) as g (g.key)}
                      {#if g.work}
                        <li data-role="tool"><ToolGroup count={g.items.length}><ol class="plain grouped-entries">{#each g.items as x (x.index)}{@render entry(x.item, false)}{/each}</ol></ToolGroup></li>
                      {:else}{@render entry(g.item, false)}{/if}
                    {/each}
                  {/if}
                </ol>
                {#if !follow}<button type="button" class="btn small tr-jump" data-tr-jump onclick={jumpLatest}>Jump to latest{#if unread}{' '}<span class="tr-unread" data-tr-unread>{newEntriesText(unread)}</span>{/if}</button>{/if}
                </div>
              {/if}
            </div>
          </section>
          {/if}
          </div>

          {#if continuation === 'ready' && !trErr && !parentOf && !reviewerSession && sel.project}
            {#key sel.id}<AcpPrompt project={selProject} session={sel} onstart={openAcp} />{/key}
          {/if}
          {#if sel.project}
            <div class="panel"><div class="body">
              {#key sel.id}<TransferredFiles project={selProject} session={selId} />{/key}
            </div></div>
          {/if}

          <section class="panel" aria-labelledby="qi-h">
            <header><h2 id="qi-h">Queued injections {#if inj}<span class="count">{queued.pending.length} pending</span>{/if}</h2>
              <span class="faint small">{live(sel) ? 'Read from the controller every 3 seconds' : 'Read when the session changes or on Refresh transcript'}</span></header>
            <div class="body">
              {#if injErr}<p class="note bad" role="alert">{injErr}</p>{/if}
              {#if !inj && !injErr}<p class="hint">Loading injections...</p>
              {:else if inj}
                {#if !queued.pending.length}<p class="hint">Nothing is waiting. {inj.length ? `${inj.length} earlier ${inj.length === 1 ? 'message was' : 'messages were'} sent.` : 'Nothing has been sent to this session.'}</p>
                {:else}
                  <ol class="plain stack tight" aria-label="Pending injections">
                    {#each queued.pending as r, i (r.id)}
                      <li class="item-card"><div class="between"><span class="cluster"><span class="pos" aria-label="Position {i + 1}">{i + 1}</span><span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>pending</span><b>{r.kind}</b></span>
                        <span class="faint xs">sent {relTime(r.created_at, ui.now)}</span></div>
                        <div style="margin-top:var(--s-2)"><Markdown text={r.text} label="{r.kind} message" compact /></div>
                        <p class="sub">{r.kind === 'steer' ? 'Interrupts the current turn.' : 'Delivered after the current turn ends.'}</p></li>
                    {/each}
                  </ol>
                {/if}
                {#if queued.settled.length}
                  <details class="disclosure"><summary>Delivery history <span class="count">{queued.settled.length}</span></summary>
                    <div class="dbody">
                      {#each queued.settled as r (r.id)}
                        <div class="item-card"><div class="between"><span class="cluster"><code class="state {r.state}">{r.state}</code><b>{r.kind}</b></span>
                          <span class="faint xs">sent {relTime(r.created_at, ui.now)}{r.delivered_at ? `, delivered ${relTime(r.delivered_at, ui.now)}` : ', not delivered'}</span></div>
                          <div style="margin-top:var(--s-2)"><Markdown text={r.text} label="{r.kind} message" compact /></div></div>
                      {/each}
                    </div></details>
                {/if}
              {/if}
            </div>
          </section>

          {#if !reviewerSession && !transcript?.some(t => t.role === 'acp_session' || t.role === 'acp_starting')}<section class="panel" aria-labelledby="ct-h">
            <header><h2 id="ct-h">Steer or queue a message</h2></header>
            <div class="body">
              {#if live(sel)}{#key sel.id}<RunGuidance session={selId} showStop={false} showPending={false} />{/key}
              {:else}<p class="hint">This session is {sel.status}; it cannot take new messages.</p>{/if}
              <InfoNote topic="steer, queue and stop">Steer interrupts the current turn. Queue starts a new turn after the current turn ends. Stop ends the session.</InfoNote>
            </div>
          </section>{/if}

          <section class="panel" aria-labelledby="us-h">
            <header><h2 id="us-h">Usage and trace</h2></header>
            <div class="body">
              {#if usageErr}<p class="note bad" role="alert">{usageErr}</p>{/if}
              {#if usage}
                {#if usage.records}<UsageTiles summary={usage} label="Usage of this session" />
                {:else}<p class="hint" data-usage-empty>No usage has been recorded for this session. The controller reports no tokens, cost or timing for it.</p>{/if}
                <dl class="kv">
                  <dt>Context</dt><dd data-session-context>{#if sctxErr}<span class="bad-t" role="alert">Could not be read: {sctxErr}</span>{:else if sctx === undefined}<span class="faint">loading...</span>{:else}<span class="cluster"><ContextMeter snap={sctx} empty="text" name="Session context" spendingPath={meterSpendingPath(sel?.project, sel?.id)} /></span>{/if}</dd>
                  {#if usage.records}<dt>Records</dt><dd>{num(usage.records)}</dd>
                  <dt>Cache read share</dt><dd>{pct(stats.cacheShare)} <span class="faint">cache read / (input + cache read + cache write)</span></dd>{/if}
                </dl>
              {:else if !usageErr}<p class="hint">Loading usage...</p>{/if}
              <h4>Persisted trace</h4>
              {#if myTraceErr}<p class="note bad" role="alert">{myTraceErr} <button type="button" class="btn small" onclick={() => loadMyTrace(sel.id)}>Retry</button></p>
              {:else if myTrace === undefined}<p class="hint">Loading traces...</p>
              {:else if !myTrace}<p class="hint">No persisted trace references this session.</p>
              {:else}<p class="sub"><code class="state {outcome(myTrace)}">{outcome(myTrace)}</code> trace <code>{shortId(myTrace.id)}</code> | {myTrace.event_count} events
                | <a href={apiUrl(`/traces/${enc(myTrace.id)}/export/markdown`)} target="_blank" rel="noopener">Markdown</a> | <a href={apiUrl(`/traces/${enc(myTrace.id)}/export/jsonl`)} target="_blank" rel="noopener">JSONL</a></p>{/if}
            </div>
          </section>
        {/if}
      </div>
    </div>

  {:else if top === 'traces'}
    <p class="hint">Persisted traces. An unknown outcome is not a success.<InfoNote topic="traces">Persisted traces. An outcome of unknown means the controller could not confirm how the session ended; it is not a success.</InfoNote></p>
    {#if traceErr}<p class="note bad" role="alert">{traceErr}</p>{/if}
    <section class="panel" aria-labelledby="tc-h">
      <header><h2 id="tc-h">Traces {#if traces}<span class="count">{traces.sessions.length}{traces.total > traces.sessions.length ? ` of ${traces.total}` : ''}</span>{/if}</h2></header>
      <div class="body">
        {#if !traces}<p class="hint">Loading traces...</p>
        {:else if !traces.sessions.length}<div class="empty"><StateArt name="sessions" /><h3>No traces</h3><p>No session trace has been persisted yet.</p></div>
        {:else}<div class="stack tight">{#each traces.sessions as t (t.id)}
          <details class="disclosure" ontoggle={e => { if (e.currentTarget.open) openTraceDetail(t.id); }}>
            <summary><code class="state {outcome(t)}">{outcome(t)}</code> <b>{t.goal || t.agent}</b> <span class="faint">{t.agent} | {t.event_count} events | {relTime(t.started_at, ui.now)}</span></summary>
            <div class="dbody">
              <p class="sub">Trace <code>{t.id}</code>{t.finished_at ? `, finished ${relTime(t.finished_at, ui.now)}` : ', not finished'}
                | <a href={apiUrl(`/traces/${enc(t.id)}/export/markdown`)} target="_blank" rel="noopener">Export Markdown</a> | <a href={apiUrl(`/traces/${enc(t.id)}/export/jsonl`)} target="_blank" rel="noopener">Export JSONL</a></p>
              {#if traceDetailErr[t.id]}<p class="note bad" role="alert">{traceDetailErr[t.id]} <button type="button" class="btn small" onclick={() => retryTraceDetail(t.id)}>Retry</button></p>
              {:else if !traceDetail[t.id]}<p class="hint">The complete redacted events load when you open this trace.</p>
              {:else}<ol class="plain trace-events" aria-label="Trace events">{#each traceDetail[t.id].events as e, i (i)}<li class="trace-ev"><div class="ev"><code>{e.kind}</code><span class="grow"></span><time class="faint xs" datetime={e.at}>{relTime(e.at, ui.now)}</time></div>{#if e.detail}<Markdown text={e.detail} label="{e.kind} detail" compact />{/if}</li>{/each}</ol>{/if}
            </div>
          </details>
        {/each}</div>
        {#if traces.sessions.length < traces.total}<div><button type="button" class="btn small" disabled={traceMoreBusy} onclick={loadMoreTraces} data-more-traces>{traceMoreBusy ? 'Loading...' : 'Load more'}</button></div>{/if}{/if}
      </div>
    </section>

  {:else if top === 'runs'}
    <section class="panel" aria-labelledby="rn-h">
      <header><h2 id="rn-h" tabindex="-1">Worker runs {#if runs}<span class="count" data-runs-count>{shownRuns.length} of {runs.length}{runsShort ? ' loaded' : ''}</span>{/if}</h2>
        <label class="sel"><span class="sr">Scope</span><select bind:value={runScope}><option value="project" disabled={!ui.project}>Cards in this project</option><option value="all">All runs</option></select></label></header>
      <div class="body flush">
        <p class="hint pad-note">{#if runsShort}<span data-runs-limit>This list holds all open runs and the {runsLimit} newest closed runs. Older closed runs are not in it.</span>{' '}{/if}<InfoNote topic="runs">Worker runs report liveness through heartbeats. The list is re-read from the controller every 3 seconds.</InfoNote></p>
        {#if runsErr}<p class="note bad" role="alert" style="margin:var(--s-3)">{runsErr}</p>{/if}
        {#if !runs && !runsErr}<PanelSkeleton label="Loading runs..." />
        {:else if runs && !shownRuns.length}<div class="empty"><h3>No runs</h3><p>{runs.length ? `${runsShort ? 'None of these runs belongs' : 'No run belongs'} to a card in this project. ${runsShort ? 'Show more closed runs, or choose' : 'Choose'} All runs to see the rest.` : 'No worker run has been recorded.'}</p></div>
        {:else if runs}
          <ul class="rows">
            {#each shownRuns as r (r.id)}
              <li><button class="rowbtn" aria-pressed={runSel === r.id} onclick={() => (runSel = r.id)}>
                <span class="grow"><span class="title truncate block">{cardTitle(r.card_id)}</span>
                  <span class="sub">worker {r.worker} | attempt {shortId(r.attempt_id)} | heartbeat {relTime(r.last_heartbeat, ui.now)} | failures {r.failures}</span></span>
                <span class="run-state"><StalledMark id={r.card_id} plain /><code class="state {r.state}">{r.terminal ? `${r.state}, ${r.terminal}` : r.state}</code></span>
              </button></li>
            {/each}
          </ul>
        {/if}
        {#if runsShort}<p class="pad-note"><button type="button" class="btn small" aria-busy={runsMore} onclick={moreRuns} data-more-runs>{runsMore ? 'Loading...' : `Show ${RUNS_PAGE} more closed runs`}</button></p>{/if}
      </div>
    </section>
    <section class="panel" aria-labelledby="rl-h">
      <header><h2 id="rl-h">Selected run</h2></header>
      <div class="body">
        <Combo label="Run" bind:value={runSel} options={runChoices} loading={runs === null && !runsErr} error={runsErr}
          empty={runs && runs.length ? `${runsShort ? 'No loaded run' : 'No run'} belongs to a card in this project. Choose All runs.` : 'No worker run has been recorded by the controller.'} placeholder="Search runs by card, worker or state" />
        {#if run}
          <dl class="kv">
            <dt>Run ID</dt><dd><code>{run.id}</code> <span class="faint">read-only</span></dd>
            <dt>State</dt><dd><span class="cluster"><code class="state {run.state}">{run.state}</code><StalledMark id={run.card_id} /></span></dd>
            <dt>Worker</dt><dd>{run.worker}</dd><dt>Card</dt><dd>{cardTitle(run.card_id)} <code>{shortId(run.card_id)}</code></dd><dt>Attempt</dt><dd><code>{shortId(run.attempt_id)}</code></dd>
            <dt>Last heartbeat</dt><dd><time datetime={run.last_heartbeat} title={clock(run.last_heartbeat)}>{relTime(run.last_heartbeat, ui.now)}</time></dd>
            <dt>Terminal</dt><dd>{run.terminal ?? 'not terminal'}</dd><dt>Failures</dt><dd>{run.failures}</dd>
          </dl>
          <form class="inline-form" onsubmit={e => { e.preventDefault(); heartbeat(); }}>
            <label class="field"><span>Heartbeat note</span><input bind:value={hbNote}></label><button class="btn" disabled={ui.busy}>Record heartbeat</button></form>
          <div class="cluster"><span class="muted">Mark terminal:</span>
            {#each ['completed', 'review', 'blocked'] as k (k)}<ConfirmButton label={k} confirmLabel="Confirm {k}" danger={false} disabled={ui.busy || run.state === 'terminated'} onconfirm={() => terminal(k)} />{/each}</div>
        {/if}
      </div>
    </section>
    <section class="panel" aria-labelledby="rc-h">
      <header><h2 id="rc-h">Reclaim stale runs</h2></header>
      <div class="body">
        <p class="hint">A run reports before each tool call. A long build or model answer can be silent for several minutes and still work.</p>
        <form class="inline-form" onsubmit={e => e.preventDefault()}>
          <label class="field"><span>Stale after (seconds)</span><input type="number" min="1" max={RECLAIM_MAX_SECS} bind:value={reclaimSecs}></label>
          <label class="field"><span>Failure limit</span><input type="number" min="1" max={RECLAIM_MAX_LIMIT} bind:value={reclaimLimit}></label>
          <ConfirmButton label="Reclaim" confirmLabel="Confirm reclaim" disabled={!canReclaim} onconfirm={reclaim} /><RoleNeed need={reclaimNeed} what="reclaiming runs" /></form>
        {#if reclaimErr}<p class="note bad" role="alert" data-reclaim-error>{reclaimErr}</p>{/if}
        {#if !reclaimErr && Number(reclaimSecs) < RECLAIM_DEFAULT_SECS}<p class="hint warn-t" data-reclaim-short>Less than 10 minutes can match runs that still work.</p>{/if}
        {#if !reclaimErr && runs}
          {#if stale.length}
            <div class="note warn stack tight" data-reclaim-affected>
              <p><b>{stale.length} {stale.length === 1 ? 'run matches' : 'runs match'} now.</b> Reclaim marks each one as failed and stops its guarded commands. Its card keeps its status until you release it, or is blocked at the failure limit.</p>
              <ul class="plain stack tight">
                {#each stale as r (r.id)}<li class="small wrap-any" data-reclaim-run={r.id}>{#if cardIds.has(r.card_id)}<button type="button" class="link" onclick={() => openRunCard(r.card_id)}>{cardTitle(r.card_id)}</button>{:else}{cardTitle(r.card_id)} <span class="faint">(not in this project)</span>{/if}
                  <span class="faint">last report {relTime(r.last_heartbeat, ui.now + runClock)}, {r.failures} {r.failures === 1 ? 'failure' : 'failures'}.{' '}</span>{#if r.failures + 1 >= Number(reclaimLimit)}<b>Its card will be blocked.</b>{/if}</li>{/each}
              </ul>
            </div>
          {:else}<p class="hint" role="status" data-reclaim-none>{runProject ? 'No run of this project' : 'No run'} was silent for this time.</p>{/if}
        {/if}
        {#if reclaimNote}<p class="note warn" role="status" data-reclaim-note>{reclaimNote}</p>{/if}
        {#if reclaimed}<p class="note {reclaimed.blocked?.length ? 'warn' : 'ok'}" role="status" data-reclaimed>{reclaimText(reclaimed)}</p>{/if}
      </div>
    </section>

  {:else}
    <section class="panel" aria-labelledby="bc-h">
      <header><h2 id="bc-h">Broadcast</h2></header>
      <form class="body form narrow" onsubmit={e => { e.preventDefault(); broadcast(); }}>
        <p class="muted">At least one recipient is required.<InfoNote topic="broadcast">Send an attributed message through the controller's messaging layer. At least one recipient is required.</InfoNote></p>
        <dl class="kv"><dt>Sender</dt><dd data-broadcast-sender>{sender} <span class="faint">{ui.auth?.principal?.name ? 'your sign-in' : 'this page'}</span></dd><dt>Channel</dt><dd>broadcast <span class="faint">the controller's default; it has no channel list</span></dd></dl>
        <Combo multiple label="Recipients" bind:values={b.recipients} options={recipChoices} loading={ui.agents === null && !ui.agentsError && runs === null}
          error={ui.agentsError && !recipChoices.length ? ui.agentsError : ''} empty="No agent is defined and no run or session names a worker yet. Define an agent in Control Center, then return." placeholder="Search known agents and workers"
          hint={recipChoices.length ? 'Known names: defined agents, workers of known runs and agents of known sessions. The controller has no list of addresses seen in messaging.' : ''} />
        <label class="field"><span>Message</span><textarea rows="4" required bind:value={b.body}></textarea></label>
        <p class="hint" class:bad-t={!ui.project}>{ui.project ? `Project scope: ${nameOf(ui.project)}.` : 'Open a project first: a broadcast is scoped to a project.'}</p>
        <div><button class="btn primary" disabled={ui.busy || !b.body.trim() || !b.recipients.length || !ui.project}>Send broadcast</button></div>
      </form>
    </section>
    {#if receipts}
      <section class="panel" aria-labelledby="dr-h">
        <header><h2 id="dr-h">Delivery receipts</h2></header>
        <div class="body">
          {#if !receipts.length}<p class="hint">The controller returned no receipts. Nobody was addressed.</p>
          {:else}<ul class="plain">{#each receipts as r, i (i)}<li class="sub"><code class="state {r.state}">{r.state}</code> to {r.recipient} <span class="faint">message {r.message_id}</span></li>{/each}</ul>{/if}
        </div>
      </section>
    {/if}
  {/if}
  </div>
</div>

<style>
  .run-state { display: inline-flex; align-items: center; gap: var(--s-2); flex: none; }
  /* Pin and Archive are equal actions: the same tone until a session is pinned. */
  .acts .pin:not([aria-pressed='true']) { color: var(--text); }
  .session-actions { align-self: center; margin-inline-end: var(--s-2); }
  .session-actions summary { cursor: pointer; }
  .session-actions:not([open]) .acts { display: none; }
  .session-actions .acts { display: flex; flex-wrap: wrap; gap: var(--s-1); }
  /* 2.10: Jump to latest floats inside the transcript box, so it never covers the composer or the page below. */
  .tr-wrap { position: relative; }
  .tr-jump { position: absolute; left: 50%; bottom: var(--s-3); transform: translateX(-50%); z-index: var(--z-sticky); max-width: calc(100% - 2 * var(--s-3));
    border-color: var(--accent); background: var(--surface); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tr-unread { color: var(--accent); font-weight: 600; }
  /* On a narrow screen the row actions go to their own line, so the goal and the meta line keep the full width. */
  @media (max-width: 560px) {
    .rowitem { flex-wrap: wrap; }
    .rowitem > .rowbtn { flex-basis: 100%; }
    .rowitem > .session-actions { margin: 0 var(--s-3) var(--s-2) auto; }
  }
</style>
