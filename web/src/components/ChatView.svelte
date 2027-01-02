<script>
  import StateArt from './StateArt.svelte';
  // Operator console for the orchestrator, over POST /api/chat. The controller parses slash commands, $skills and @tools, applies the actions and answers with
  // {text, commands, skills, tool_calls, actions}. Everything shown comes from those answers, from a session transcript or from /api/usage and /api/tools.
  // This page writes no reply of its own. A plain message goes to the model chosen in the selector (a model route or a direct provider, sent as route_key or
  // provider_id); the answer carries `model` (who answered) and `error` (why there is no reply). A controller that reports no model is shown as such, never guessed.
  import {onDestroy, tick, untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import Markdown from './Markdown.svelte';
  import HarnessNotice from './HarnessNotice.svelte';
  import NoProject from './NoProject.svelte';
  import ChatComposer from './ChatComposer.svelte';
  import MiniContext from './MiniContext.svelte';
  import AcpModelPicker from './AcpModelPicker.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {blockOf} from '../lib/auth.js';
  import {acpContinuation} from '../lib/acp.js';
  import {sameEntries} from '../lib/sessionFollow.js';
  import Readiness from './Readiness.svelte';
  import ChatRouteSwitch from './ChatRouteSwitch.svelte';
  import ChatPop from './ChatPop.svelte';
  import ChatDetails from './ChatDetails.svelte';
  import JobStrip from './JobStrip.svelte';
  import {phone} from '../lib/phone.svelte.js';
  import Dialog from './Dialog.svelte';
  import {meterSpendingPath} from '../lib/spending.js';
  import InfoNote from './InfoNote.svelte';
  import ToolCallRow from './ToolCallRow.svelte';
  import AnswerText from './AnswerText.svelte';
  import InteractionCard from './InteractionCard.svelte';
  import ZenToggle from './ZenToggle.svelte';
  import ZenWork from './ZenWork.svelte';
  import ChatDensityToggle from './ChatDensityToggle.svelte';
  import LineHead from './LineHead.svelte';
  import CheckpointRestore from './CheckpointRestore.svelte';
  import {turnCheckpoints, restoreRows} from '../lib/checkpoints.js';
  import {isReviewerSession} from '../lib/sessions.js';
  import {stopCleanupWarning} from '../lib/stopReceipt.js';
  import {chatScope, lastChat, rememberChat, readingPosition, bookmark} from '../lib/chatView.js';
  import {chatDrafts, unrecordedText} from '../lib/chatDraft.js';
  import {zenParts, runs as zenRuns, workStats, callStats, toolRuns} from '../lib/zen.js';
  import ToolGroup from './ToolGroup.svelte';
  import LiveToolParts from './LiveToolParts.svelte';
  import {ui, projectLabel, goTo, submit, cards, need} from '../lib/store.svelte.js';
  import {readinessView, modelStep} from '../lib/catalog.js';
  import {api, post, put, enc, noteStatus, apiUrl, outcomeUnknown} from '../lib/api.js';
  import {profileMention, profileOptions, profilesPath} from '../lib/profiles.js';
  import {targetLabel as profileModelLabel} from '../lib/phaseModels.js';
  import {relTime, clock, sessionOptions, redactText, shortId, liveSession} from '../lib/format.js';
  import {chatModelOptions, chatModelFields, modelInfo, chatRouteInEffect} from '../lib/routing.js';
  import {chatContextPath, fromEvent, normalize, sessionCompactions, withLiveCompactions, pickerTarget, pickerText, windowText} from '../lib/context.js';
  import {isBusy} from '../lib/concurrency.js';
  import {chatSkillRecords, skillCatalog, actionInfo, actionStatus, visibleActions, toolNames} from '../lib/orchestrator.js';
  import {sseParser, streamTurn, applyEvent, finishTurn, stopTurn, splitTurn, thinkLabel, atBottom, approvalPath, recordingNote, controlText, streamOutcome, answerText, hasNewerInput, unrecordedReply, withoutLiveTurn, unansweredRows} from '../lib/chatstream.js';
  import {askedReplies, CORRECTION_PREFIX, FAILED_PREFIX} from '../lib/openui.js';
  import CorrectionNote from './CorrectionNote.svelte';
  import {liveStream, liveSid, trackStream, noteStreamSession, releaseStream} from '../lib/chatLive.js';
  import {deliveredRole} from '../lib/steering.js';
  import ApprovalChoices from './ApprovalChoices.svelte';
  import AgentChangeReview from './AgentChangeReview.svelte';
  import ExtensionChangeReview from './ExtensionChangeReview.svelte';
  import ApprovalDisclosure from './ApprovalDisclosure.svelte';
  import ApprovalDetails from './ApprovalDetails.svelte';
  import {approvalBody, isAgentOrInstall} from '../lib/agentChangeReview.js';
  import {isExtensionChange} from '../lib/extensionChangeReview.js';
  import {chatHistory} from '../lib/toolfmt.js';
  import AttachmentList from './AttachmentList.svelte';
  import {rememberRecords} from '../lib/attachrecords.js';
  import {callImages} from '../lib/images.js';
  import SubagentBlock from './SubagentBlock.svelte';
  import MessageRow from './MessageRow.svelte';
  import MessageCall from './MessageCall.svelte';
  import ChildCardBlock from './ChildCardBlock.svelte';
  import GuidanceLine from './GuidanceLine.svelte';
  import {messagesPath, readsById, isMessagingLine} from '../lib/messages.js';
  import {allParts, asksIn, agentCompletions} from '../lib/subagents.js';

  let {mini = false, onminimize, onexpand, oncollapse} = $props();
  let miniContext = $state();
  // Only the request carries the page. A failed turn can be put back and
  // retried from a different page without copying the previous context.
  const outgoing = input => miniContext?.attach(input) ?? input;
  let sessions = $state(null), sessErr = $state(''), sid = $state(''), history = $state(null), histErr = $state('');
  let commands = $state(null), cmdErr = $state(''), cmdLoading = $state(false), skills = $state(null), skillErr = $state(''), tools = $state(null), toolErr = $state('');
  let usage = $state(null), usageErr = $state(''), routes = $state(null), providers = $state(null), modelErr = $state(''), noRoutes = $state(false), routesErr = $state('');
  let text = $state(''), composer = $state(), sending = $state(false), listEl = $state(), starting = $state(false);
  let listHeight = $state(0);
  // Streaming (M7.26): the turn being streamed, its AbortController, whether the list follows the stream, operator choices per thinking block and per approval.
  let reading = $state(false), follow = $state(true), thinkOpen = $state({}), decisions = $state({}), rev = $state(0);
  let recovering = $state(''), recoveryError = $state(''), partial = $state(''), lostIndex;
  const detached = $derived(!!recovering && recovering === eff && !reading);
  const streaming = $derived(reading || detached);
  let approvalAuth;
  $effect(() => {
    const principal = ui.auth.principal;
    const current = principal ? `${principal.id}:${principal.role}` : '';
    if (current !== approvalAuth) {
      approvalAuth = current;
      untrack(() => { for (const decision of Object.values(decisions)) delete decision.reviewed; });
    }
  });
  const newChatDisabled = $derived(starting || sending || streaming);
  let abortCtl = null;
  // Stop with a recorded session asks the controller to stop the run and keeps reading, so the subagents' finished
  // events arrive. stopping is true from the request until the stream ends; stopErr keeps a refusal.
  let stopping = $state(false), stopErr = $state(''), stopTimer = 0, streamSid = $state(''), streamKey = $state('');
  let injectErr = $state(''), queueRevision = $state(0);
  const guidanceSession = $derived(detached ? recovering : streamKey === key ? streamSid : '');
  let snapshots = $state([]), restore = $state(null), rewindNote = $state(''), rewindError = $state(''), checkpointError = $state('');
  const canRestore = $derived(!reviewerSession && !need('POST', '/checkpoints/id/restore'));
  const checkpoints = $derived(turnCheckpoints(snapshots));
  // App recreates this view when its project or account changes. Its in-flight reads
  // and the open session therefore belong only to the original scope.
  const scope = chatScope(ui.auth, ui.project);
  const uid = Math.random().toString(36).slice(2, 7);
  const draftKey = JSON.stringify([scope || uid, '']);
  const key = $derived(sid ? JSON.stringify([scope || uid, sid]) : draftKey);
  let mounted = true;
  // A recorded draft whose turn the controller is still answering stays in the store: dropping it here would
  // lose the turn, and a reopened view adopts the live stream instead of reading the transcript once.
  onDestroy(() => { mounted = false; if (recorded && !liveStream(draftKey)) delete ui.chat[draftKey]; });
  const turns = $derived(ui.chat[key] ?? []);
  const catalogLine = $derived(specialist ? `${scopedSkills?.length ?? 0} skills granted to ${activeProfile.name}.` : scopedSkills ? `${commands ? `${commands.length} commands` : 'Type / to load commands'}, ${scopedSkills.length} skills${tools && !toolErr ? ` and ${tools.length} tools` : ''} from the controller.` : '');
  const modelOpts = $derived(chatModelOptions((routes ?? []).filter(r => !r.project_id || r.project_id === ui.project), providers));
  const modelSel = $derived(modelOpts.find(o => o.value === ui.chatModel[ui.project])?.value ?? '');
  const disabledCount = $derived((providers ?? []).filter(p => !p.enabled).length);
  const ready = $derived(readinessView(ui.readiness));
  // Only the labels follow the shared poll. Replacing the active session would also refresh draft and profile state.
  const polledTitles = $derived(new Map((ui.sessions ?? []).filter(s => s.project === ui.project && s.title).map(s => [s.id, s.title])));
  const sessionChoices = $derived(sessionOptions(sessions?.map(s => polledTitles.has(s.id) ? {...s, title: polledTitles.get(s.id)} : s)));
  const sel = $derived((sessions ?? []).find(s => s.id === sid));
  // M773: a sessionless chat that called a subagent is recorded from then on in the parent session the controller made (subagent_started's
  // parent_session). Later turns, Stop and the child links use it. On return,
  // the transcript is read from the controller, not from the tab's draft.
  let recorded = $state('');
  const bound = $derived(sid ? '' : recorded);
  const eff = $derived(sid || bound);
  const sessionName = $derived(polledTitles.get(eff) || (sid ? sel?.title || sel?.goal || sel?.agent || shortId(sid) : bound ? `recorded ${shortId(bound)}` : 'not recorded'));
  const reviewerSession = $derived(isReviewerSession(eff));
  let profiles = $state(null), profileError = $state(null), profileOpen = $state(false), profilePrompt = $state(null);
  let draftProfile = $state(''), sessionProfiles = $state({}), switchError = $state('');
  const profileChoices = $derived(profileOptions(profiles));
  const hasProfiles = $derived(!reviewerSession && !!(profiles?.length || profileError));
  const profileId = $derived(eff ? (sessionProfiles[eff] ?? sessions?.find(s => s.id === eff)?.profile_id ?? draftProfile) : draftProfile);
  const activeProfile = $derived(profiles?.find(row => row.id === (profileId || 'general')));
  const specialist = $derived(Boolean(activeProfile && activeProfile.id !== 'general'));
  const profileDisabled = $derived(reviewerSession || sending || streaming || ui.busy || !!parentOf || !!cardRun || !!need('POST', '/chat') || !!sid && (acp || !history));
  let skillRecords = $state([]);
  const scopedSkills = $derived(skills && skillCatalog(skillRecords.filter(record => record.config?.hub
    ? record.config.hub.grants.includes(profileId || 'general')
    : !specialist || (record.trusted && record.status === 'enabled' && activeProfile.skill_ids.includes(record.id))))
    .filter(skill => !specialist || skill.name !== 'orchestrator'));
  let answerSwitch = null;
  async function loadProfiles() {
    const project = ui.project;
    profiles = null; profileError = null; if (!project) return;
    try { const result = await api(profilesPath(project)); if (project === ui.project) profiles = result.profiles; }
    catch (e) { if (project === ui.project) profileError = e; }
  }
  function confirmSwitch(row) {
    profilePrompt = row;
    return new Promise(resolve => (answerSwitch = resolve));
  }
  function finishSwitch(accepted) {
    profilePrompt = null;
    answerSwitch?.(accepted);
    answerSwitch = null;
  }
  async function switchProfile(row, confirm = true) {
    if (!row || profileDisabled || profilePrompt) return false;
    const k = key, session = eff;
    if (confirm && !(await confirmSwitch(row))) return false;
    if (k !== key || session !== eff || profileDisabled) return false;
    switchError = '';
    if (!session) { draftProfile = row.value; return true; }
    if ((profileId || 'general') === row.value) return true;
    const ok = await submit(async () => {
      const updated = await put(`/sessions/${enc(session)}/profile`, {profile_id: row.value});
      sessionProfiles[session] = updated.profile_id;
    }, `Switched to ${row.label}.`, row.label);
    if (!ok) switchError = ui.failure;
    return ok;
  }
  // A subagent's own session is read-only for chat: the controller refuses POST /api/chat for it.
  const parentOf = $derived(sel?.parent_id || '');
  const cardRun = $derived(sel?.card_id || '');
  let acpOpen = $state(false), registration = $state(''), registry = $state(null), registryError = $state('');
  let modelId = $state(''), blocked = $state(false), acpError = $state('');
  let acceptedAgents = $state({}), visit = 0, sessionsRequest = 0, historyRequest = 0;
  const acpPath = $derived(`/projects/${enc(ui.project)}/acp/prompt`);
  const acpNeed = $derived(blockOf(ui.auth, 'POST', acpPath, {signedIn: true}));
  const acpOptions = $derived((registry ?? []).map(a => ({value: a.name, label: a.name, sub: a.command})));
  const canChoose = $derived(!eff && !pendingRestore && !restoring && !turns.length && !newChatDisabled);
  const acp = $derived(sid ? !!acceptedAgents[sid] || !!history?.some(e => e.role?.startsWith('acp_')) : !!registration);
  const acpAgent = $derived(sid ? sel?.agent || acceptedAgents[sid] : registration);
  const continuation = $derived(acpContinuation(sel?.status, history));
  const checking = $derived(!!sid && (!history || !sel));
  const acpUnavailable = $derived(!!acpNeed || ui.busy || !acpAgent || checking || !!parentOf || !!cardRun ||
    (sid ? continuation !== 'ready' || !!sessErr || !!histErr || (acceptedAgents[sid] && acceptedAgents[sid] !== sel.agent)
      : !canChoose || !acpOptions.some(a => a.value === registration)) ||
    !!activeProfile?.archived || (!!profileId && profileId !== 'general' && !activeProfile));
  $effect(() => {
    if (!(acpOpen && modelOpen) || sid || registry || acpNeed) return;
    let current = true;
    registryError = '';
    api('/acp/agents').then(rows => { if (current) registry = rows; })
      .catch(e => { if (current) registryError = e.message; });
    return () => { current = false; };
  });
  // A dropped reader does not stop the controller. Follow the recorded run rather
  // than starting another turn while it still holds the session lease.
  $effect(() => {
    const last = turns.at(-1);
    if (!eff || streaming || sending || acp || parentOf || cardRun || reviewerSession) return;
    if (last?.lostSession === eff) {
      partial = answerText(last); lostIndex = last.messageIndex;
      last.lostSession = '';
      recovering = eff;
    }
    // A reload loses the reader too. An empty newly created session is also
    // "running", but has no unanswered input and must still offer Send.
    else if (!last && sel?.status === 'running' && unansweredRows(history)) recovering = eff;
  });
  // Only read the accepted session. A prompt is never retried, even if the first read fails.
  $effect(() => {
    const reconnect = detached;
    if (!reconnect && (!sid || !acp || (sel && !liveSession(sel) && !sessErr && !histErr))) return;
    const id = eff, project = ui.project, k = key;
    let current = true, timer;
    async function refresh() {
      if (document.hidden) { timer = setTimeout(refresh, 2000); return; }
      try {
        const rows = await api(`/sessions?project=${enc(project)}`);
        if (!current) return;
        const entries = await api(`/sessions/${enc(id)}/transcript`);
        if (!current) return;
        const list = rows.filter(s => s.project === project);
        const session = list.find(s => s.id === id);
        if (reconnect && !session) throw new Error('The recorded session is not in this project.');
        sessions = list;
        histErr = sessErr = '';
        if (reconnect) {
          recoveryError = '';
          if (entries.length && ui.chat[k]?.length) ui.chat[k] = [];
          if (!liveSession(session)) {
            recovering = ''; stopping = false;
          }
          if (!detached || !unansweredRows(entries) || hasNewerInput(entries, lostIndex)) partial = '';
        }
        if (!sameEntries(history, entries)) {
          history = entries;
          rev++;
        }
      } catch (e) {
        if (current && reconnect) recoveryError = e.message;
        else if (current) sessErr = e.message;
      }
      if (current) timer = setTimeout(refresh, 2000);
    }
    timer = setTimeout(refresh, reconnect ? 0 : 2000);
    return () => { current = false; clearTimeout(timer); };
  });
  async function sendAcp(input, att, cleanup) {
    if (!att || att.ids.length || !input.trim() || blocked || acpUnavailable || starting || !mounted || chatScope(ui.auth, ui.project) !== scope) return false;
    const here = visit, session = sid, agent = acpAgent, prompt = input.trim();
    const body = {agent, prompt: outgoing(prompt)};
    if (session) body.session_id = session;
    else if (draftProfile) body.profile_id = draftProfile;
    if (modelId) body.model_id = modelId;
    sending = true; acpError = ''; acpOpen = modelOpen = false;
    try {
      const reply = await post(acpPath, body);
      const id = reply?.session_id;
      if (typeof id !== 'string' || !id.trim() || (session && id !== session)) throw new Error('Missing or unexpected session.');
      cleanup?.();
      if (!mounted || here !== visit || chatScope(ui.auth, ui.project) !== scope) return true;
      acceptedAgents[id] = agent;
      if (!session && text && text.trim() !== prompt && !need('PUT', '/sessions/id/draft')) recordText(id);
      selectSession(id);
      // A resume keeps the same id, so the sid effect will not reload its transcript.
      await loadSessions();
      if (session && mounted && id === sid) await loadHistory();
      return true;
    } catch (e) {
      if (mounted && here === visit) acpError = e.status >= 400 && e.status < 500 && e.status !== 408
        ? `ACP prompt refused: ${e.message}` : 'Outcome unknown. Check Sessions before sending again. The prompt was not retried.';
      return false;
    } finally { sending = false; }
  }
  function sessionDraft(id, project = ui.project) {
    return chatDrafts.forSession(scope, project, id,
      () => chatScope(ui.auth, project) === scope && !need('PUT', '/sessions/id/draft'));
  }
  const promptDraft = $derived(!parentOf && !cardRun && (sel || recorded) ? sessionDraft(eff) : null);
  // The text of the blank chat. It waits here while a session is open, and goes with the session that this chat starts.
  const blankText = unrecordedText(scope);
  const unrecorded = $derived(eff || pendingRestore || restoring ? null : blankText);
  function recordText(id) { sessionDraft(id)?.edit(text); if (blankText) blankText.text = ''; }
  // @agent completion: GET /api/agents?project=ID lists the effective definitions of this project; the global list is the fallback.
  let projAgents = $state(null);
  const agentSugg = $derived([
    ...profileChoices.map(row => ({name: row.label, description: `Profile · ${row.sub || 'Switch after confirmation'}`})),
    ...(!specialist ? agentCompletions(projAgents?.agents ?? ui.agents, projAgents?.global ?? ui.agentsGlobal, ui.project)
      .filter(agent => !profileChoices.some(row => row.label.toLowerCase() === agent.name.toLowerCase())) : [])
  ]);
  async function loadAgents() { const p = ui.project; projAgents = null; if (!p) return; try { const r = await api(`/agents?project=${enc(p)}`); if (p === ui.project) projAgents = r; } catch { /* the global list stays */ } }
  const orchestrator = $derived(ui.agentsGlobal?.name ?? 'orchestrator');
  // A message the controller refused has no actions. A reply that failed for lack of a model keeps its actions (a tool can still have run), so the no-reply row sits before them.
  // M7.27: context occupancy of this chat (session scope with a session, else the project's chat), updated live from `event: context`.
  let ctx = $state(null), ctxErr = $state(''), modelOpen = $state(false), sessOpen = $state(false);
  const effRoute = $derived(chatRouteInEffect(routes, ui.project));
  const chatRoute = $derived(effRoute.route ? {...effRoute.route, key: effRoute.key} : null);
  const target = $derived(pickerTarget(modelSel, routes, providers, chatRoute, normalize(ctx)?.model ?? ''));
  const targetLabel = $derived(pickerText(target));
  const targetTitle = $derived(`${target.via === 'default' ? 'Auto: the controller picks the model.' + (target.model ? ` The latest measured request used ${target.model}.` : '') : `${target.via === 'chat-route' ? `Chat route ${target.route}` : target.via === 'route' ? `Route ${target.route}` : 'Direct provider'}: ${[target.provider, target.model].filter(Boolean).join(' / ')}.`} ${target.via === 'default' ? '' : windowText(target.window) + '.'}`.trim());
  const awaitingDecision = p => p.kind === 'approval' && !p.orphan && !['approved', 'denied', 'expired'].includes(p.decision) && !['approved', 'denied'].includes(decisions[p.requestId]?.state);
  const waiting = $derived(turns.some(t => t.streaming && allParts(t.parts).some(awaitingDecision)) ||
    (detached && histRows.some(m => !m.reverted && m.tools?.some(awaitingDecision))));
  const runState = $derived(waiting ? {label: 'waiting for approval', tone: 'warn', k: 'waiting'} : stopping ? {label: 'stopping', tone: 'warn', k: 'stopping'} : streaming ? {label: 'running', tone: 'info', k: 'running'} : null);
  async function loadContext() {
    const id = eff, path = chatContextPath(ui.project, id), k = key; ctx = null; ctxErr = ''; if (!path) return;
    try { const r = await api(path); if (k === key && id === eff) ctx = r; } catch (e) { if (k === key && id === eff) ctxErr = e.message; }
  }
  $effect(() => { key; eff; untrack(loadContext); });
  // The compactions of the whole session, from its record. The context event counts only the current run, so a notice of a running turn is added
  // by its ID until the record has it. A rewind takes rows out of the transcript, so the record is read again when its notices change.
  let recordedCompactions = $state(null);
  const noticeRows = $derived((history ?? []).filter(e => e.role === 'harness_notice' && !e.reverted).map(e => e.index ?? e.at).join());
  $effect(() => {
    const id = eff; noticeRows; streaming;
    if (!id) { recordedCompactions = {id, total: 0, entries: []}; return; }
    let current = true;
    if (untrack(() => recordedCompactions?.id) !== id) recordedCompactions = null;
    api(`/sessions/${enc(id)}`).then(r => { const c = sessionCompactions(r); if (current) recordedCompactions = c && {id, ...c}; }).catch(() => { if (current) recordedCompactions = null; });
    return () => { current = false; };
  });
  const compactions = $derived(withLiveCompactions(recordedCompactions, turns.flatMap(t => (t.parts ?? []).filter(p => p.kind === 'harness_notice').map(p => p.notice))));

  function selectSession(id) {
    if (detached) { recovering = ''; recoveryError = ''; partial = ''; stopping = false; }
    visit++;
    registration = modelId = acpError = '';
    acpOpen = blocked = false;
    pendingRestore = ''; restoring = ''; restoreNote = '';
    // Drop the old transcript now: the follow effect runs before the new one loads.
    if (id !== sid) history = null;
    sid = id; follow = true;
    rememberChat(scope, ui.reopenChat ? id : '');
  }
  function newChat() {
    if (newChatDisabled) return;
    composer?.clearInput(); // The saved draft of this chat stays; only Discard draft deletes it.
    selectSession('');
    recorded = ''; text = ''; draftProfile = ''; sessOpen = false;
    delete ui.chat[draftKey];
  }
  // A stream a previous instance of this view left running keeps the chat open where the turn lives:
  // restoring the remembered session instead would hide the in-flight turn and read the transcript once.
  let pendingRestore = $state(ui.reopenChat && !liveStream(draftKey) ? lastChat(scope) : ''), restoring = $state(''), restoreNote = $state('');
  function fallback(reason, forget) {
    if (forget) rememberChat(scope, '');
    pendingRestore = ''; restoring = ''; sid = ''; recorded = '';
    restoreNote = reason;
    delete ui.chat[draftKey];
  }
  // The session check on an unknown-outcome turn: read the controller again so the operator can see whether
  // the message was answered. A lost response never rewinds anything and never sends the message again.
  // The session an auto-recorded turn made is read too: it is the known transcript of that turn.
  async function checkUnknownTurn() { await loadSessions(); if (sid) await loadHistory(); else if (recorded) selectSession(recorded); }
  async function loadSessions() {
    if (!ui.project) return;
    const project = ui.project, request = ++sessionsRequest;
    try {
      const rows = await api(`/sessions?project=${enc(project)}`);
      if (!mounted || request !== sessionsRequest) return;
      sessions = rows.filter(s => s.project === project); sessErr = '';
      if (pendingRestore && !ui.chatOpenSession) {
        if (sessions.some(s => s.id === pendingRestore)) {
          restoring = sid = pendingRestore; pendingRestore = '';
          follow = readingPosition(scope, sid) === null;
        } else fallback('The last chat is no longer in this project’s session list.', true);
      }
    } catch (e) {
      if (!mounted || request !== sessionsRequest) return;
      sessErr = e.message;
      if (pendingRestore) fallback(`Could not reopen the last chat. ${e.message}`, false);
    }
  }
  async function loadHistory() {
    const request = ++historyRequest;
    history = null; histErr = ''; if (!sid) return; const id = sid;
    try {
      let h = await api(`/sessions/${enc(id)}/transcript`);
      if (!mounted || id !== sid || request !== historyRequest) return;
      const top = restoring === id ? readingPosition(scope, id) : null;
      // A turn the controller is still answering stays on the page: clearing it here would drop Stop, let a
      // second send fork the run and duplicate the user line when the next frame folds. The transcript
      // repeats the in-flight message and its first rows; the live turn draws them once, so the repeated rows go.
      const liveTurn = liveStream(key)?.turn ?? null;
      const keep = liveTurn ? (ui.chat[key] ?? []).filter(t => t.id === liveTurn.id) : [];
      if (keep.length) {
        h = withoutLiveTurn(h, liveTurn.input);
        history = h; ui.chat[key] = keep;
      } else { history = h; ui.chat[key] = []; }
      await tick();
      if (!mounted || id !== sid || request !== historyRequest) return;
      if (listEl) listEl.scrollTop = top ?? listEl.scrollHeight;
      restoring = '';
    } catch (e) {
      if (!mounted || id !== sid || request !== historyRequest) return;
      if (restoring === id) fallback(`Could not reopen the last chat. ${e.message}`, [403, 404, 410].includes(e.status));
      else histErr = e.message;
    }
  }
  async function loadCheckpoints() {
    const id = eff; if (!id) return;
    try { const rows = await api(`/checkpoints?session=${enc(id)}`); if (id === eff) { snapshots = rows; checkpointError = ''; } }
    catch (e) { if (id === eff) { snapshots = []; checkpointError = e.status === 404 ? 'This controller has no checkpoint endpoint.' : e.message; } }
  }
  async function rewind(verb) {
    if (sending || streaming || !canRestore) return false;
    if (!eff) { rewindError = 'Start a recorded session to use undo or redo.'; return false; }
    const id = eff; sending = true; rewindError = ''; rewindNote = '';
    try {
      const report = await post(`/sessions/${enc(id)}/${verb}`, {}, 120000);
      if (id === eff) {
        rewindNote = `${verb === 'undo' ? 'Undone' : 'Redone'}.${report.kept.length ? ` Kept: ${report.kept.join(', ')}.` : ''}`;
        if (!sid && recorded === id) sid = id;
        await loadHistory(); await loadCheckpoints();
      }
      return true;
    } catch (e) { rewindError = e.message; return false; }
    finally { sending = false; }
  }
  async function loadCatalogs() {
    skills = null; skillErr = ''; tools = null; toolErr = ''; if (!ui.project) return; const p = ui.project;
    // The controller recognises every project skill plus the trusted, enabled user-scope skills, so both lists are read.
    try {
      const [r, u] = await Promise.all([api(`/extensions?kind=skill&scope=project:${p}`), api('/extensions?kind=skill&scope=user')]);
      if (p === ui.project) {
        const records = chatSkillRecords(r, u);
        skillRecords = records;
        skills = skillCatalog(records);
      }
    } catch (e) { skillErr = e.message; skills = skillCatalog([]); skillRecords = []; }
    try { const r = await api('/tools'); if (p === ui.project) tools = toolNames(r); } catch (e) { toolErr = e.message; tools = []; }
  }
  // Reload the read-only catalog each time a slash draft begins.
  let commandRequest = 0;
  async function loadCommands() {
    const p = ui.project, id = ++commandRequest;
    if (!p) return;
    cmdLoading = true; cmdErr = '';
    const current = () => p === ui.project && id === commandRequest;
    try {
      const r = await api(`/commands?project=${enc(p)}`);
      if (!Array.isArray(r)) throw new Error('Unexpected command catalog.');
      if (current()) commands = r;
    } catch (e) { if (current()) { commands = null; cmdErr = e.message; } }
    finally { if (current()) cmdLoading = false; }
  }
  async function loadUsage() {
    const s = eff;
    try { const u = await api(s ? `/usage?session=${enc(s)}` : '/usage'); if (eff === s) { usage = u; usageErr = ''; } } catch (e) { usage = null; usageErr = e.message; }
  }
  // Routes and providers are read when the view opens. A missing endpoint is said so; it is not an empty list.
  async function loadModels() {
    routes = null; providers = null; modelErr = ''; noRoutes = false; routesErr = ''; if (!ui.project) return; const p = ui.project, errs = [];
    try { const r = await api('/model-routes'); if (p === ui.project) routes = r; } catch (e) { routes = []; if (/\(404\)/.test(e.message)) noRoutes = true; else { routesErr = e.message; errs.push(`Model routes: ${e.message}`); } }
    try { const r = await api('/providers'); if (p === ui.project) providers = r; } catch (e) { providers = []; errs.push(`Providers: ${e.message}`); }
    if (p === ui.project) modelErr = errs.join(' ');
  }
  async function reloadRoutes() { try { routes = await api('/model-routes'); routesErr = ''; } catch (e) { routesErr = e.message; } }
  $effect(() => { untrack(() => { loadProfiles(); loadSessions(); loadCatalogs(); loadModels(); loadAgents(); }); });
  // M7.31: the inbox opens a chat session here.
  $effect(() => { const s = ui.chatOpenSession; if (s) untrack(() => { selectSession(s); ui.chatOpenSession = ''; }); });
  $effect(() => { sid; untrack(loadHistory); });
  $effect(() => { eff; restore = null; snapshots = []; rewindNote = ''; rewindError = ''; checkpointError = ''; if (eff && canRestore) loadCheckpoints(); });
  $effect(() => { eff; usage = null; loadUsage(); });
  // A stream a previous instance of this view left running (navigated away and back while the controller was
  // still answering): adopt it so the turn keeps rendering, Stop keeps working and a second send stays
  // blocked, instead of dropping the turn. The reader releases the entry when the turn settles.
  let adopted = null;
  $effect(() => {
    const k = key, entry = liveStream(k);
    if (!entry || entry.owner === uid) return;
    adopted = entry;
    reading = true; abortCtl = entry.ctl; streamKey = k; stopErr = ''; injectErr = '';
    entry.viewer = uid;
    return () => {
      if (entry.viewer === uid) entry.viewer = null;
      adopted = null; reading = false; abortCtl = null; streamSid = ''; streamKey = ''; clearTimeout(stopTimer); stopping = false;
    };
  });
  $effect(() => {
    const k = key, made = liveSid(k), entry = liveStream(k);
    if (!made || !entry || entry.owner === uid) return;
    streamSid = made;
    untrack(() => bindRecorded(k, made, entry.turn, ''));
  });

  async function scroll() {
    await tick();
    if (!follow || !listEl) return;
    listEl.scrollTop = !eff && !turns.length ? 0 : listEl.scrollHeight;
  }
  function onListScroll() {
    if (pendingRestore || restoring || (!eff && !turns.length)) return;
    follow = atBottom(listEl);
    if (eff && (history || recorded)) bookmark(scope, eff, follow ? null : listEl.scrollTop);
  }
  async function jumpLatest() {
    follow = true; unseen = false;
    await scroll();
    listEl?.focus({preventScroll: true});
  }
  // Follow the stream only while the operator is at the bottom of the list, including async media height growth.
  $effect(() => { rev; turns.length; listHeight; if (follow) scroll(); });
  $effect(() => {
    const el = listEl;
    if (!el || typeof ResizeObserver === 'undefined') return;
    let last = el.scrollHeight;
    const ro = new ResizeObserver(() => {
      if (el.scrollHeight !== last) {
        last = el.scrollHeight;
        if (follow) el.scrollTop = !eff && !turns.length ? 0 : el.scrollHeight;
      }
    });
    for (const child of el.children) ro.observe(child);
    const mo = new MutationObserver(() => {
      for (const child of el.children) ro.observe(child);
    });
    mo.observe(el, {childList: true});
    return () => { ro.disconnect(); mo.disconnect(); };
  });
  // 2.10: output that arrives while the operator reads above is counted, never scrolled to.
  let unseen = $state(false);
  let seenRev = 0;
  $effect(() => { const r = rev; untrack(() => { if (r !== seenRev && !follow) unseen = true; seenRev = r; }); });
  $effect(() => { if (follow) untrack(() => { unseen = false; }); });
  // 2.11: an operator turn that ended without the controller's answer (the stream broke or was stopped) can put its
  // text back in the message box. Nothing is sent: only Send leaves again, and attachments are never replayed.
  let putBack = $state({});
  const canPutBack = t => !t.streaming && !t.unknown && !t.delivered && !t.inputRole && !!t.input?.trim()
    && ((!t.done && !t.error && !!(t.streamError || t.stopped)) || !!t.error || (!!t.modelError && !t.parts?.some(p => p.kind !== 'harness_notice')));
  function putBackText(t) {
    const r = composer?.restoreText(t.input);
    putBack[t.id] = r === 'restored' || r === 'same'
      ? `The message is back in the message box. It was not sent again${t.attachments?.length ? '; its attachments were not put back' : ''}. Edit it, then press Send to try again.`
      : r === 'newer' ? 'The message box has newer text, so it was kept. Send or clear that text first, then put this message back.'
      : 'The message box is not available now.';
  }

  // Frames of a stream left running by a previous instance of this view keep landing (a reopened view renders
  // them); writes for keys no reader tracks any more are dropped.
  // force keeps a completed write (a JSON fallback answer) even when this view is gone and no stream tracks the key.
  const store = (k, turn, force) => { if (!force && !mounted && !liveStream(k)) return; const list = ui.chat[k] ?? []; ui.chat[k] = list.some(x => x.id === turn.id) ? list.map(x => (x.id === turn.id ? structuredClone(turn) : x)) : [...list, structuredClone(turn)]; rev++; };
  const refusal = (k, at, input, message, attachments = []) => { ui.chat[k] = [...(ui.chat[k] ?? []), {id: at + 'e', at, input, error: message, actions: [], tools: [], text: '', parts: [], attachments}]; };
  const unknownOutcome = (k, at, input, attachments = []) => { ui.chat[k] = [...(ui.chat[k] ?? []), {id: at + 'u', at, input, unknown: true, actions: [], tools: [], text: '', parts: [], attachments}]; };
  const now = () => performance.now();
  function bindRecorded(k, made, turn, submitted) {
    if (!mounted || k !== key || k !== draftKey || eff || typeof made !== 'string' || !made) return;
    if (text && text !== submitted && !need('PUT', '/sessions/id/draft')) recordText(made);
    recorded = made; turn.recordingStarted = made;
    sessionProfiles[made] = draftProfile || 'general';
    if (ui.reopenChat) rememberChat(scope, made);
  }

  // A message goes to POST /api/chat/stream. Events are folded into a plain turn object and copied to the page once per animation frame, so a fast
  // stream re-renders the Markdown at most once per frame. The promise resolves when the controller accepted the message (the stream opened), so the
  // composer clears then; the rest arrives in the background. POST /api/chat answers only when the stream route is definitively unsupported (404/405);
  // a lost or unreadable response keeps the draft and says the outcome is unknown instead of resending.
  // M7.32: att = {ids, records} of the files sent with the message (from the composer chips). Their IDs go out as attachment_ids, and the turn
  // keeps the records for the thumbnails under the message.
  async function send(input, att = null, cleanup = null) {
    if (reviewerSession || checking || pendingRestore || restoring || !mounted) return false;
    if (acp) return !sending && !streaming && !parentOf && !cardRun && sendAcp(input, att, cleanup);
    const submitted = att ? text : '';
    if (!specialist && (input.trim() === '/undo' || input.trim() === '/redo')) return rewind(input.trim().slice(1));
    // The records come from the composer's state; a plain copy, because the turn is stored with structuredClone.
    const ids = Array.isArray(att?.ids) ? [...att.ids] : [], recs = ids.length ? $state.snapshot(att.records ?? []) : [];
    if ((!input && !ids.length) || sending || streaming || liveStream(key) || !ui.project || parentOf || cardRun) return false;
    const mention = profileMention(input, profiles);
    if (mention) {
      if (!(await switchProfile(mention))) return false;
      input = mention.input;
      if (!input && !ids.length) return true;
    }
    sending = true; follow = true; const k = key, at = new Date().toISOString(), id = at + (ui.chat[k]?.length ?? 0);
    const selectedProfile = profileId || activeProfile?.id;
    const body = {project_id: ui.project, ...(eff ? {session_id: eff} : !input.trimStart().startsWith('/') ? {record_session: true} : {}), ...(selectedProfile ? {profile_id: selectedProfile} : {}), ...(!activeProfile?.model ? chatModelFields(modelSel, modelOpts) : {}), input: outgoing(input), ...(ids.length ? {attachment_ids: ids} : {})};
    if (ids.length) rememberRecords(recs);
    const withAtt = turn => (ids.length ? Object.assign(turn, {attachments: recs}) : turn);
    const ctl = new AbortController();
    // Reserve the key before the request leaves: a navigation away and back must adopt the pending turn
    // instead of letting a second send fork the run, and every release below names this reader's entry.
    const turn = withAtt(streamTurn(input, at, id));
    const entry = {turn, ctl, sid: eff, owner: uid};
    trackStream(k, entry);
    let res = null, threw = false;
    try { res = await fetch(apiUrl('/chat/stream'), {method: 'POST', headers: {'Content-Type': 'application/json', Accept: 'text/event-stream'}, body: JSON.stringify(body), signal: ctl.signal}); }
    catch { threw = true; }
    const outcome = streamOutcome(res, threw);
    if (outcome === 'json') {
      // The stream route is definitively unsupported (404/405): nothing ran, so the JSON answer cannot duplicate a turn.
      try {
        const r = await post('/chat', body, 120000), done = finishTurn(turn, r, now());
        bindRecorded(k, r?.session_id, done, submitted);
        // A completed fallback answer is stored even when the view is gone: the turn must not be lost by navigation.
        store(k, done, true);
        if (!mounted && r?.session_id && ui.reopenChat) rememberChat(scope, r.session_id);
        // A completed response is a terminal acceptance: the draft may be cleaned up.
        cleanup?.();
        if (r?.context && k === key) ctx = r.context; if (sid) loadSessions(); return true;
      }
      catch (e) { if (e.unknown) unknownOutcome(k, at, input, recs); else refusal(k, at, input, e.message, recs); return false; }
      finally { releaseStream(k, entry); sending = false; await scroll(); loadUsage(); if (sid && canRestore) loadCheckpoints(); if (sid && k === key && histRows.some(m => m.redoable)) loadHistory(); }
    }
    if (outcome === 'unknown') {
      // The response was lost or unreadable after the request may have been accepted. Resending could run the
      // turn twice, so the draft stays and the turn says the outcome is unknown, with a session check.
      releaseStream(k, entry);
      unknownOutcome(k, at, input, recs);
      sending = false; await scroll(); return false;
    }
    if (!res.ok) {
      releaseStream(k, entry);
      noteStatus('/chat/stream', res.status);
      const detail = await res.json().catch(() => ({}));
      // A proxy gave up on the controller, which can have accepted the message.
      if ([502, 504, 524].includes(res.status) && !detail.error) unknownOutcome(k, at, input, recs);
      else refusal(k, at, input, `/chat/stream: ${detail.error || res.statusText || 'request failed'} (${res.status})`, recs);
      sending = false; await scroll(); return false;
    }
    store(k, turn); abortCtl = ctl; reading = true; sending = false; streamSid = eff; streamKey = k; stopErr = ''; injectErr = '';
    streamTurnRef = turn; read(res, turn, k, ctl, entry, submitted, cleanup);
    return true;
  }
  // cleanup is the composer's draft handoff: it runs only after the turn reaches its end with the controller's done answer,
  // never while the stream is still running or when it broke, so a failed send keeps the draft.
  async function read(res, turn, k, ctl, entry, submitted, cleanup) {
    let frame = 0;
    const flush = () => { frame = 0; store(k, turn); };
    const later = () => { if (!frame) frame = requestAnimationFrame(flush); };
    const parser = sseParser((name, data) => {
      if (name === 'injection_delivered' && data?.injection?.id) {
        if (frame) cancelAnimationFrame(frame);
        splitTurn(turn, data.interrupted, now()); flush();
        const row = data.injection;
        turn = Object.assign(streamTurn(row.text, row.delivered_at, row.id), {inputRole: deliveredRole(row), delivered: true, stopVia: turn.stopVia, messageIndex: row.message_index});
        streamTurnRef = turn; const entry = liveStream(k); if (entry) entry.turn = turn; queueRevision++; later();
        return;
      }
      if (name === 'done' && turn.stopVia === 'controller') turn.stopped = true;
      if (name === 'session_started' && Number.isInteger(data?.message_index)) turn.messageIndex = data.message_index;
      if (name === 'done' && turn.delivered && Number.isInteger(turn.messageIndex)) data = {...data, message_index: turn.messageIndex};
      applyEvent(turn, name, data, now()); later();
      // M773: the controller recorded a parent session for a sessionless chat; adopt it once, and say so on this turn.
      // The done frame may carry session_id when the controller recorded the root session lazily.
      const made = name === 'subagent_started' ? turn.parentSession :
        (name === 'session_started' || name === 'done') && typeof data?.session_id === 'string' ? data.session_id : '';
      if (made && !streamSid) {
        streamSid = made; noteStreamSession(k, made); bindRecorded(k, made, turn, submitted);
      }
      // The meter follows the stream: each model request reports its prompt size; the done answer carries the recorded snapshot.
      if (k === key && name === 'context') ctx = fromEvent(normalize(ctx) ?? ctx, data);
      else if (k === key && name === 'done' && data?.context) ctx = data.context;
    });
    try {
      const reader = res.body.getReader(), dec = new TextDecoder();
      // done and error end the turn: stop reading then, even if the connection stays open a moment longer.
      for (;;) { const {value, done} = await reader.read(); if (done) break; parser.push(dec.decode(value, {stream: true})); if (!turn.streaming) { reader.cancel().catch(() => {}); break; } }
      if (turn.streaming) { parser.push(dec.decode()); parser.end(); }
      if (turn.streaming && turn.stopVia === 'controller') stopTurn(turn, now());
      if (turn.streaming) {
        turn.lostSession = entry.sid;
        applyEvent(turn, 'error', 'The stream ended before the controller sent the final answer. What arrived is kept.', now());
      }
    } catch (e) {
      if (ctl.signal.aborted || turn.stopVia === 'controller') stopTurn(turn, now());
      else {
        turn.lostSession = entry.sid;
        applyEvent(turn, 'error', `The stream broke: ${e.message}. What arrived is kept.`, now());
      }
    } finally {
      if (frame) cancelAnimationFrame(frame); flush(); releaseStream(k, entry);
      // The reader ended with this view gone. A recorded session's transcript lives on the controller: remember
      // it so reopening offers it, and drop the stale tab copy instead of keeping an unbound turn.
      if (!mounted && entry.sid) { if (ui.reopenChat) rememberChat(scope, entry.sid); if (!entry.viewer) delete ui.chat[k]; }
      reading = false; abortCtl = null; stopping = false; clearTimeout(stopTimer); streamTurnRef = null; loadUsage(); if (sid) loadSessions(); if (sid && canRestore) loadCheckpoints(); if (sid && k === key && histRows.some(m => m.redoable)) loadHistory();
      if (cleanup && turn.done) cleanup();
    }
  }
  // Without a recorded session there is nothing the controller can stop by id: the page stops listening (the fetch is aborted).
  // With one, a Stop injection stops the run and its subagents, and the stream is read to its end. If that request fails, or the stream
  // does not end within 20 seconds, the page stops listening as before.
  let streamTurnRef = null;
  async function inject(kind, text) {
    const id = guidanceSession;
    if (!id || stopping) return false;
    injectErr = '';
    const message = outgoing(text);
    const ok = await submit(() => post(`/sessions/${enc(id)}/inject`, {kind, text: message}),
      kind === 'steer' ? 'Steer requested.' : 'Message queued.', id, {concurrent: true});
    if (id === guidanceSession) { if (ok) queueRevision++; else injectErr = outcomeUnknown(ui.failure) ? `Result not known. ${ui.failure} Your text is still in the message box.` : `${kind === 'steer' ? 'The steer message was not sent' : 'The message was not queued'}: ${String(ui.failure || 'another action is still running').replace(/\.\s*$/, '')}. Your text is still in the message box.`; }
    return ok;
  }
  async function stop() {
    if (detached) {
      if (stopping) return;
      const id = recovering;
      stopping = true; stopErr = '';
      try {
        const receipt = await post(`/sessions/${enc(id)}/inject`, {kind: 'stop'});
        if (id === recovering) stopErr = stopCleanupWarning(receipt);
      } catch (e) {
        if (id === recovering) { stopping = false; stopErr = outcomeUnknown(e) ? `Result not known. ${e.message}` : `The controller did not stop the run: ${e.message}`; }
      }
      return;
    }
    const s = streamSid, ctl = abortCtl;
    if (!s || !ctl) { ctl?.abort(); return; }
    if (stopping) return;
    stopping = true; stopErr = '';
    const t = streamTurnRef ?? adopted?.turn ?? null; if (t) t.stopVia = 'controller';
    try {
      const receipt = await post(`/sessions/${enc(s)}/inject`, {kind: 'stop'});
      // The stop is committed; a cleanup failure is a warning, never a repeat.
      const warning = stopCleanupWarning(receipt);
      if (warning) stopErr = `The run stopped. ${warning}`;
      stopTimer = setTimeout(() => { if (abortCtl === ctl) ctl.abort(); }, 20000);
    }
    catch (e) { stopErr = outcomeUnknown(e) ? `Result not known. ${e.message} This page stopped listening.` : `The controller did not stop the run: ${e.message}. This page stopped listening instead.`; if (t) t.stopVia = ''; ctl.abort(); }
  }
  // M7.31: a Button in an openui-lang block of an answer sends its message as the operator's next chat message.
  async function blockAction(r) {
    if (sending || streaming) throw new Error('The orchestrator is still answering. Press the button again when the answer is complete.');
    const before = turns.at(-1)?.id, ok = await send(r.text), last = turns.at(-1);
    if (!ok && last?.unknown && last.id !== before) throw Object.assign(new Error('The controller can have accepted the message. Check the session in the conversation before you press the button again.'), {unknown: true});
    if (!ok) throw new Error('The controller refused the message; the reason is in the conversation.');
    return true;
  }
  // Approve or deny an Ask-gated tool call from its card. The outcome stays on the card; the controller's error text is shown there unchanged.
  async function decide(p, verb, remember = 'once', reviewedHash, reviewed) {
    const rid = p.requestId; if (!rid || decisions[rid]?.state === 'sending' || decisions[rid]?.state === 'approved' || decisions[rid]?.state === 'denied') return;
    const principal = ui.auth.principal;
    decisions[rid] = {state: 'sending', verb, error: ''};
    const ok = await submit(() => post(approvalPath(rid, verb), approvalBody(p.name, verb, p.options?.length && remember, reviewedHash)), `${verb === 'approve' ? 'Approved' : 'Denied'} ${p.name} in chat.`, p.name, {concurrent: true});
    decisions[rid] = ok ? {state: verb === 'approve' ? 'approved' : 'denied', verb, remembered: verb === 'approve' && !!p.options?.length && remember === 'project', reviewed: principal === ui.auth.principal ? reviewed : undefined} : {state: 'failed', verb, error: ui.failure || 'Another action is still running. Try again when it finishes.'};
    if (decisions[rid].state === 'failed' && outcomeUnknown(decisions[rid].error)) decisions[rid].waits = await stillWaits(rid);
  }
  // Is an approval request still pending in the controller? null when that cannot be read.
  async function stillWaits(rid) {
    try { return (await api('/permissions/pending')).some(r => r.id === rid); } catch { return null; }
  }
  // M773: Open session on a subagent block opens the child's read-only transcript here; its note links back to the parent.
  function openChild(id) { if (id) { selectSession(id); loadSessions(); } }
  const thinkShown = (t, i, p) => thinkOpen[t.id + ':' + i] ?? (p.endedAt === null && p.startedAt !== null);
  const lastIsText = t => t.parts?.at(-1)?.kind === 'text';
  // Resolves to {id} of the selected new session, or {error} when none was started. The composer waits on it
  // before it uploads files it held in memory.
  async function startSession() {
    if (acp || sending) return {error: 'Start a new chat first.'};
    if (starting || !ui.project) return {error: 'A session is already starting.'}; starting = true;
    try {
      const s = await post('/sessions', {agent: orchestrator, project: ui.project, goal: 'Operator chat', ...(profileId ? {profile_id: profileId} : {})});
      if (!mounted) return {error: 'Chat was closed.'};
      if (!eff && text && !need('PUT', '/sessions/id/draft')) recordText(s.id);
      sessions = [...(sessions ?? []), s]; selectSession(s.id); await loadSessions();
      return {id: s.id};
    }
    catch (e) { if (outcomeUnknown(e)) await loadSessions(); sessErr = e.message; return {error: e.message}; } finally { starting = false; }
  }
  // Persisted transcript entries (M7.28): tool rows recorded between a message and the answer sit inside the answer, as in the live stream; an
  // "echo" mark when the controller's answer repeats the message before it.
  const histRows = $derived(chatHistory(acp ? history?.filter(e => !['acp_starting', 'acp_session'].includes(e.role)) : history));
  // The rest of a cut-off reply, without the text that the record shows by now. It belongs after those rows.
  const partialRest = $derived(unrecordedReply(partial, history));
  const partialAfter = $derived(!detached || !partialRest || turns.length ? -1 : partialRest.length < partial.trim().length ? histRows.length - 1
    : histRows.findLastIndex(row => !row.reverted && ['user', 'queued', 'steer'].includes(row.role)));
  const restoreAt = $derived(restoreRows(histRows));
  const askedRows = $derived(askedReplies(histRows));
  // The operator message after each transcript row: a recorded openui-lang block that this message answered stays answered after a reload.
  const nextInput = $derived.by(() => { const out = []; let next = ''; for (let i = histRows.length - 1; i >= 0; i--) { out[i] = next; if (['user', 'steer', 'queued'].includes(histRows[i].role)) next = histRows[i].text; } return out; });
  // M775: read state of this session's agent messages, read when the history or a finished turn has messages.
  let chatReads = $state(null);
  const msgCount = $derived((history ?? []).filter(e => e?.role === 'message').length + turns.reduce((n, t) => n + allParts(t.parts).filter(p => p.kind === 'message' || p.messages?.length).length, 0));
  $effect(() => {
    const id = eff, p = ui.project, n = msgCount; streaming;
    if (!id || !p || !n || streaming) return;
    let active = true;
    api(messagesPath({project: p, session: id})).then(r => { if (active) chatReads = readsById(r); }).catch(() => { if (active) chatReads = null; });
    return () => { active = false; };
  });
  // Raw data is opt-in (M7.28): approval arguments and action JSON show only after Raw.
  let rawOn = $state({});
  const cardTitle = id => cards().find(c => c.id === id)?.title ?? '';
  // M7.37: Compact chat density draws each message head as one `HH:MM nick>` line (LineHead); Comfy keeps the M7.26 blocks unchanged.
  const dense = $derived(ui.chatDensity === 'compact');
  const starters = $derived([
    ['Plan next steps', 'Suggest the next steps for this project. Check the board for dependencies and priorities first.'],
    ...(cards().some(c => c.status === 'blocked')
      ? [['Review blockers', 'Summarize the blocked cards. What would unblock each one?']]
      : [['Summarize work', 'Summarize the current project board and highlight work that needs my attention.']]),
    ...(specialist ? [] : [['Show commands', '/help']])
  ]);
  // A phone has little height. In Zen, and while its keyboard is open, the header is one row: session, run state and Chat options, which holds
  // the rest. An open Profile panel keeps the full header, because the keyboard that it opens must not close it.
  const slim = $derived(phone.narrow && !mini && !!ui.zen);
  const slimHead = $derived(slim || (phone.low && !mini && !profileOpen));
  let headEl = $state(), moreOpen = $state(false);
  // The header changes under the focused switch: keep the focus on its equal in the new header.
  $effect.pre(() => {
    const now = slimHead;
    if (!now) moreOpen = false;
    if (!untrack(() => headEl?.contains(document.activeElement))) return;
    tick().then(() => { if (!document.activeElement || document.activeElement === document.body) headEl?.querySelector(now ? '[data-more-btn]' : '[data-zen-toggle]')?.closest('button')?.focus(); });
  });
  const tone = t => (t === 'bad' ? 'bad' : t === 'warn' ? 'warn' : t === 'ok' ? 'ok' : t === 'unknown' ? 'unknown' : 'info');
</script>

<style>
  [data-reverted] > .msg { opacity: .65; }
  /* A status badge in a message body keeps its own width (the body is a grid). */
  /* :global keeps the Comfy markup free of scope classes (the m737 snapshot compares it). */
  .console :global(.m-body > .badge) { justify-self: start; }
  /* A phone header has two rows: title, project and view toggles, then the Session and Profile buttons and the run state (CH-4). */
  .c-break { display: none; }
  @media (max-width: 560px) {
    .console .c-head > h2 { order: 0; }
    .console .c-head > .c-proj { order: 1; flex: 1 1 0; min-width: 0; overflow: hidden; }
    .console .c-head > .c-modes { order: 2; }
    .console .c-head > .c-break { order: 3; display: block; flex-basis: 100%; height: 0; }
    /* The two buttons share the second row with the run state. Each keeps its content width and is never stretched to a half row; the
       session gives way first, down to a readable part, so the run state does not wrap alone. */
    .console .c-head > :global(.cpop) { order: 4; flex: 0 1 auto; min-width: 0; }
    .console .c-head > :global(.cpop:has([data-session-pop])) { flex: 1 1 90px; max-width: max-content; }
    .console .c-head > :global(.cpop > .cpop-btn) { width: 100%; }
    .console .c-head :global(.cpop-v) { flex: 1 1 auto; text-align: start; }
    .console .c-head > .badge { order: 5; }
  }
  /* The session value says what it is ("not recorded", "recorded ...", a goal), and the button name keeps "Session", so a phone drops the key. */
  @media (max-width: 420px) { .console .c-head > :global(.cpop > .cpop-btn > .cpop-k) { display: none; } }
  /* One row in every phone width: the session takes the free space, then the run state and Chat options. */
  .console .c-head.slim { flex-wrap: nowrap; }
  .console .c-head.slim > :global(.cpop:has([data-session-pop])) { flex: 1 1 0; min-width: 0; max-width: none; order: 0; }
  .console .c-head.slim > :global(.cpop > .cpop-btn) { flex: 1 1 auto; }
  .console .c-head.slim > :global(.cpop .cpop-v) { flex: 1 1 auto; max-width: none; text-align: start; }
  .console .c-head.slim > .badge { order: 1; }
  .console .c-head.slim > :global(.cpop:has([data-more-pop])) { flex: none; order: 2; }
  .console .c-head.slim > :global(.cpop:has([data-more-pop]) > .cpop-btn) { justify-content: center; min-width: var(--ctl-sm); }
  .console .c-head.slim > :global(.cpop:has([data-more-pop]) > .cpop-btn > .cpop-chev) { display: none; }
  /* In Zen and on a short phone the run badge and the Queue button already say this. The status stays for screen readers. */
  .console.slim .run-note { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
  @media (max-width: 760px) and (max-height: 600px) { .run-note { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; } }
  .console :global(.m-foot) { display: flex; justify-content: flex-end; margin-top: var(--s-2); }
  /* 2.10: Jump to latest has a row of its own over the message box, never a float over the transcript. On a phone the
     button reads "Latest" (its name stays "Jump to latest") and unseen output is an accent dot with a spoken status. */
  .jump-row { display: flex; flex: none; justify-content: center; padding: var(--s-1) var(--s-3); border-top: 1px solid var(--line-soft); background: var(--surface); }
  .jump { display: inline-flex; align-items: center; gap: var(--s-2); min-width: 0; }
  .jump > .btn { border-color: var(--accent); }
  .jl-short { display: none; }
  .ju { display: inline-flex; align-items: center; gap: var(--s-1); }
  .ju-t { color: var(--text); white-space: nowrap; }
  .ju-dot { width: 8px; height: 8px; flex: none; border-radius: var(--r-pill); background: var(--accent); }
  @media (max-width: 560px) {
    .jl-long, .ju-t { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); clip-path: inset(50%); white-space: nowrap; }
    .jl-short { display: inline; }
    .jump { gap: var(--s-1); }
  }
  .put-back { margin-top: var(--s-1); }
  .put-back .hint { margin: 0; }
</style>

{#snippet restoreButton(turn)}
  {@const checkpoint = checkpoints.get(turn)}
  {#if canRestore && checkpoint}
    <div class="m-foot"><button class="btn ghost small" type="button" disabled={sending || streaming} onclick={() => (restore = checkpoint)}>Restore to before this</button></div>
  {/if}
{/snippet}
{#if restore}
  <CheckpointRestore checkpoint={restore} onclose={() => (restore = null)} onrestored={loadHistory} />
{/if}

{#snippet picker()}
  <!-- One picker for what answers: a model, a route, or an external ACP agent. An ACP agent in use shows here in place of the model. -->
  <ChatPop label={acp ? 'ACP target' : 'Model and route'} bind:open={modelOpen} btnLabel={acp ? `ACP agent: ${acpAgent}${modelId ? ` / ${modelId}` : ''}. Details` : activeProfile?.model ? `Model: ${profileModelLabel(activeProfile.model)}, set by the profile. Details` : `Model: ${targetLabel}. Change model or route`}
    title={acp ? `ACP: ${acpAgent}${modelId ? ` / ${modelId}` : ''}` : activeProfile?.model ? `Set by the profile ${activeProfile.name}` : targetTitle} data-model-pop data-acp-pop={acp || undefined}>
    {#snippet button()}
      {#if acp}<span class="truncate cpop-v acp-label">ACP: {acpAgent}{modelId ? ` / ${modelId}` : ''}</span>
      {:else if activeProfile?.model}<span class="truncate cpop-v" data-profile-model>{profileModelLabel(activeProfile.model)}</span>
      {:else if target.model}<span class="cpop-v pick" data-picker-label><span class="pick-m truncate" data-picker-model>{target.model}</span>{' '}<span class="pick-p truncate" data-picker-provider>{`\u00b7 ${target.via === 'default' ? 'Auto' : target.provider}`}</span></span>
      {:else}<span class="truncate cpop-v" data-picker-label>{targetLabel}</span>{/if}
    {/snippet}
    {#if !acp && activeProfile?.model}<p class="hint xs">The profile {activeProfile.name} sets the model of this chat. Change it in Control Center, Profiles.</p>
    {:else if !acp}
    <div class="cp-sec">
      <span class="c-lab"><span class="eyebrow">Model</span><InfoNote topic="the chat model" data-model-note>{#if modelSel.startsWith('model:')}The next message uses this provider and model, with no fallback. The saved route and provider default stay unchanged.{:else if modelSel.startsWith('route:')}Sent as route_key: the controller uses the first usable target of this route. When none is usable, it tries the orchestrator route, the route of this project, then the first enabled provider with credentials and a default model.{:else if modelSel}Sent as provider_id: this provider answers directly, with no fallback. If it is disabled or has no credentials, the controller answers with an error.{:else}Auto: the controller picks the model itself (the orchestrator route, the route of this project, then the first enabled provider with credentials and a default model). With none of these it answers with an error.{/if}{#if noRoutes}{' '}This controller has no model routes (HTTP 404), so only direct providers are listed.{/if}{#if disabledCount}{' '}{disabledCount} disabled {disabledCount === 1 ? 'provider is' : 'providers are'} not listed.{/if}</InfoNote>
        {#if target.via !== 'default'}<span class="faint xs" data-model-window>{windowText(target.window)}</span>{/if}</span>
      <div class="c-model" data-model-select><Combo label="Model for this chat" hideLabel bind:value={() => modelSel, v => (ui.chatModel[ui.project] = v)} options={modelOpts} clearable loading={routes === null && providers === null && !modelErr}
        empty="No route or chat model is available to select. Auto stays on: the controller picks the model." placeholder="Auto: the controller picks the model" /></div>
    </div>
    <ChatRouteSwitch {routes} {providers} error={routesErr} absent={noRoutes} onsaved={reloadRoutes} />
    {/if}
    {#if acp || canChoose}
      <details class="disclosure flat c-acp" bind:open={() => acp || acpOpen, v => (acpOpen = v)}><summary>ACP agent</summary><div class="dbody">
        {#if !sid}
          <Combo label="ACP agent" options={acpOptions} loading={!registry && !registryError && !acpNeed} error={registryError}
            empty="No ACP agents registered." placeholder="Search registered agents" value={registration}
            disabled={!!acpNeed || !canChoose} onchange={value => { registration = value; acpError = ''; }} />
          {#if acp}<button type="button" class="btn small" disabled={!canChoose} onclick={() => { registration = modelId = acpError = ''; blocked = acpOpen = modelOpen = false; }}>Use regular Chat</button>{/if}
        {:else}<b class="wrap-any">ACP: {acpAgent}</b>{/if}
        <RoleNeed need={acpNeed} role="operator" what="ACP prompts" />
        {#if acp && (!sid || continuation === 'ready')}
          <AcpModelPicker project={ui.project} agent={acpAgent} profile={profileId} sessionId={sid}
            disabled={acpUnavailable || sending} bind:modelId bind:blocked />
        {/if}
        <p class="hint xs">{acp ? 'Text only. No attachments.' : 'An external agent answers in place of a model. Text only, no attachments.'}</p>
      </div></details>
    {/if}
  </ChatPop>
{/snippet}
{#snippet part(t, p, i, oninspect)}
  {#if p.kind === 'thinking'}
    {@const open = thinkShown(t, i, p)}{@const live = p.endedAt === null && p.startedAt !== null}
    <div class="think" data-thinking data-live={live ? 'true' : 'false'}>
      <button type="button" class="think-t" aria-expanded={open} aria-controls="think-{uid}-{t.id}-{i}" onclick={() => (thinkOpen[t.id + ':' + i] = !open)}>
        <span class="think-chev" aria-hidden="true"></span><span data-think-label>{thinkLabel(p)}</span>{#if live}<span class="dots" aria-hidden="true"><i></i><i></i><i></i></span>{/if}</button>
      <div class="think-b" id="think-{uid}-{t.id}-{i}" hidden={!open}><p class="pre-wrap">{redactText(p.text)}</p></div>
    </div>
  {:else if p.kind === 'text'}
    <div class="m-text" data-answer><AnswerText text={modelInfo(t).state === 'control' ? controlText(p.text) : p.text} label="assistant message" copy onaction={blockAction} disabled={t.streaming} asked={askedReplies(t.parts).has(i)} /></div>
  {:else if p.kind === 'guidance'}
    <GuidanceLine {p} />
  {:else if p.kind === 'harness_notice'}
    <HarnessNotice notice={p.notice} />
  {:else if p.kind === 'message'}
    <MessageRow msg={p} readBy={chatReads?.get(p.id)} />
  {:else if p.kind === 'child_card'}
    <ChildCardBlock child={p} />
  {:else if p.kind === 'tool' && isMessagingLine(p)}
    <MessageCall call={{name: p.name, args: p.args, output: p.output, messages: p.messages}} phase={p.state} reads={chatReads} />
  {:else if p.kind === 'tool'}
    <ToolCallRow {oninspect} call={{name: p.name, args: p.args, output: p.output, truncated: p.truncated, progress: p.progress, resourceWait: p.resourceWait}} phase={p.state} truncLimit={p.name === 'web_fetch' ? '24000' : p.name === 'mcp' ? '9000' : p.name.startsWith('forge_') ? '64000' : '4000'} {cardTitle} />
  {:else if p.kind === 'subagent'}
    <SubagentBlock part={p} renderPart={part} onopen={openChild} {cardTitle} depth={p.depth} />
  {:else if p.kind === 'interaction'}
    <InteractionCard id={p.id} seed={{kind: p.ikind, payload: p.payload, state: p.state, rev: p.rev}} />
  {:else if p.kind === 'approval'}
    {@render approval(p)}
  {/if}
{/snippet}
{#snippet approval(p, readOnly = false)}
    {@const d = decisions[p.requestId]}
    {@const state = ['approved', 'denied', 'expired'].includes(p.decision) ? p.decision : d?.state}
    {@const creationSignIn = p.name === 'agent_create' && !['operator', 'admin', 'owner'].includes(ui.auth.principal?.role)}
    {@const change = isAgentOrInstall(p.name)}
    {@const extension = isExtensionChange(p.name)}
    {@const exact = change || extension}
    {@const decided = ['approved', 'denied', 'expired'].includes(state)}
    {@const decisionDisabled = readOnly || creationSignIn || !p.requestId || d?.state === 'sending'}
    <div class:appr={!decided} data-chat-approval={p.requestId} data-state={state ?? (p.orphan ? 'orphan' : 'pending')}>
      {#if decided}
        <ApprovalDisclosure name={p.name} args={p.args} {state} remembered={p.remembered || d?.remembered} {cardTitle}>
          <ApprovalDetails part={p} {cardTitle} reviewed={ui.auth.principal ? d?.reviewed : undefined} />
        </ApprovalDisclosure>
      {:else}
      <ApprovalDetails part={p} {cardTitle} pending />
      {#if creationSignIn}<p class="hint">Sign in as an Operator, Admin, or Owner in Control Center → Access, then request creation again.</p>{/if}
      {#snippet actions(reviewedHash, reviewed)}
        <div class="cluster">
          <ApprovalChoices requestId={p.requestId} tool={p.name} resources={exact ? [] : p.resources} options={exact ? [] : p.options} disabled={decisionDisabled || (exact && !reviewedHash)} onapprove={remember => decide(p, 'approve', remember, reviewedHash, reviewed)} />
          <button type="button" class="btn small danger" data-deny disabled={decisionDisabled} onclick={() => decide(p, 'deny', 'once', undefined, reviewed)}>Deny</button>
          {#if d?.state === 'sending'}<span class="hint xs" role="status">Sending...</span>{/if}
        </div>
      {/snippet}
      {#if change}
        <AgentChangeReview requestId={p.requestId} tool={p.name} {actions} />
      {:else if extension}
        <ExtensionChangeReview requestId={p.requestId} tool={p.name} {actions} />
      {:else}{@render actions()}{/if}
      {#if d?.state === 'failed' && outcomeUnknown(d.error)}<p class="note warn slim" role="alert" data-decision-error><b>Result not known.</b> {d.error} {d.waits ? 'The controller still shows this request as waiting.' : d.waits === false ? 'This request does not wait for a decision any more.' : 'Control Center, Tool permissions shows if the request still waits.'}</p>
      {:else if d?.state === 'failed'}<p class="note bad slim" role="alert" data-decision-error>The decision was not recorded: {d.error}</p>{/if}
      {#if p.orphan}<p class="note warn slim" role="status" data-orphan>The answer finished while this call waited, so the run continued without it. A decision now updates the approval request only.</p>{/if}
      {#if !p.requestId}<p class="hint xs">The controller sent no request id, so this call cannot be decided here. Use Control Center, Tool permissions.</p>{/if}
      {/if}
    </div>
{/snippet}
{#snippet zenAsks(asks)}{#each asks as a (a.part.id + ':' + a.index)}<p class="hint xs">From subagent <b>{a.agent || 'subagent'}</b>:</p>{@render part(a.owner, a.part, a.index)}{/each}{/snippet}
{#snippet histCall(c, readOnly, answered = '')}
  {#if c.kind === 'approval'}{@render approval(c, readOnly)}{:else if c.kind === 'subagent'}<SubagentBlock part={c} onopen={openChild} {cardTitle} />{:else if c.kind === 'message'}<MessageRow msg={c} readBy={chatReads?.get(c.id)} />{:else if c.kind === 'child_card'}<ChildCardBlock child={c} />{:else if c.kind === 'progress'}<div class="m-text"><AnswerText text={c.text} label="assistant message" onaction={blockAction} disabled={readOnly} {answered} /></div>{:else if isMessagingLine(c)}<MessageCall call={c} reads={chatReads} />{:else}<ToolCallRow call={c} {cardTitle} />{/if}
{/snippet}
{#snippet jump()}
  <span class="jump" data-jump>
    <button type="button" class="btn small" data-jump-latest onclick={jumpLatest}><span class="jl-long">Jump to latest{streaming ? ' (streaming)' : ''}</span><span class="jl-short" aria-hidden="true">Latest</span></button>
    {#if unseen}<span class="ju" role="status" data-jump-unseen><span class="ju-dot" aria-hidden="true"></span><span class="ju-t hint xs">New output below</span></span>{/if}
  </span>
{/snippet}
{#snippet modes()}
  <ChatDensityToggle /><ZenToggle />
  <button type="button" class="btn small icon" aria-label="Minimize chat" title="Minimize chat" onclick={onminimize}>
    <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M2 8h12" stroke="currentColor" stroke-width="2" /></svg>
  </button>
{/snippet}
{#snippet profilePicker()}
  <Combo label="Chat profile" value={profileId || activeProfile?.id || ''} options={profileChoices} disabled={profileDisabled}
    empty="No active profiles loaded." placeholder="Search profiles"
    onchange={value => { profileOpen = moreOpen = false; switchProfile(profileChoices.find(row => row.value === value), false); }} />
  {#if profileError}<p class="note slim {profileError.status === 404 ? 'warn' : 'bad'}" role={profileError.status === 404 ? 'status' : 'alert'}>{profileError.status === 404 ? 'This controller does not have profiles.' : profileError.message} <button class="btn small" onclick={loadProfiles}>Retry</button></p>{/if}
  <button class="btn small" onclick={() => goTo('settings:profiles')}>Manage profiles</button>
{/snippet}
{#snippet putBackBar(t)}
  {#if canPutBack(t) && !reviewerSession}<div class="cluster put-back" data-put-back>
    <button type="button" class="btn small" onclick={() => putBackText(t)}>Put the message back</button>
    {#if putBack[t.id]}<p class="hint xs" role="status" data-restore-note>{putBack[t.id]}</p>{:else}<span class="hint xs">Copies your message into the message box. Nothing is sent.</span>{/if}
  </div>{/if}
{/snippet}
{#snippet meter()}
  <ChatDetails snap={ctx} error={ctxErr} {compactions} spendingPath={acp ? '' : meterSpendingPath(ui.project, eff)} {usage} {usageErr} usageScope={eff ? 'session' : 'all'} {acp}
    specialist={specialist ? activeProfile.name : ''} {catalogLine} />
{/snippet}

{#if !ui.project}
  <NoProject text="Chat talks to the orchestrator of one project." />
{:else}
<div class="stack chat-page">
  <section class="panel console" class:slim aria-labelledby="ch-h" data-chat-console>
    <!-- M7.27: one compact header row: title, project, session switcher, run state. The model and route live in the line under the message box. -->
    <header class="c-head" class:slim={slimHead} bind:this={headEl}>
      <h2 id="ch-h" class:sr={slimHead}>Chat</h2>
      {#if !slimHead}<span class="c-proj" data-context="project"><span class="truncate">{projectLabel(ui.project)}</span> <code class="faint">{shortId(ui.project)}</code></span>{/if}
      <ChatPop label="Session" bind:open={sessOpen} side="down" align="end" btnLabel="Session: {sessionName}. Change" title={eff ? `Recorded in session ${eff}` : 'Messages are kept only in this browser tab'} data-session-pop>
        {#snippet button()}<span class="cpop-k" data-sess-key>Session</span><span class="truncate cpop-v" data-session-label data-bound={bound || undefined}>{sessionName}</span>{/snippet}
        <!-- The actions come first: the session list opens under the search field and must not cover them. -->
        <div class="cluster"><button type="button" class="btn small" disabled={newChatDisabled} onclick={newChat}>New chat</button>
          <button type="button" class="btn small" disabled={starting || sending || acp} onclick={async () => { await startSession(); sessOpen = false; }}>Start recorded session</button>
          <InfoNote topic="recorded sessions">A recorded session keeps the transcript on the controller and allows file uploads. A model run starts one if you have not selected a session.</InfoNote></div>
        <div class="c-sess"><Combo label="Record in session" value={sid} options={sessionChoices} clearable={!newChatDisabled} loading={sessions === null && !sessErr} error={sessErr}
          empty="This project has no sessions. Start a recorded session, or chat without recording." placeholder="Search sessions" onchange={id => { if (id) selectSession(id); else newChat(); sessOpen = false; }} /></div>
      </ChatPop>
      {#if hasProfiles && !slimHead}
        <ChatPop label="Profile" bind:open={profileOpen} side="down" align="end" btnLabel="Profile: {activeProfile?.name ?? 'unavailable'}. Change" data-profile-pop>
          {#snippet button()}<span class="cpop-k">Profile</span><span class="truncate cpop-v" data-active-profile>{activeProfile?.name ?? 'Unavailable'}{activeProfile?.archived ? ' (archived)' : ''}</span>{/snippet}
          {@render profilePicker()}
        </ChatPop>
      {/if}
      {#if runState || eff}<span class="badge" data-tone={runState ? runState.tone : sel && liveSession(sel) ? 'ok' : 'info'} data-context="session" data-run-state={runState?.k}><span class="shape" aria-hidden="true"></span>{runState ? runState.label : sid ? `session ${sel?.status ?? 'selected'}` : 'recorded'}</span>{/if}
      {#if slimHead}
        <ChatPop label="Chat options" bind:open={moreOpen} side="down" align="end" fieldFirst={false} btnLabel="Chat options{hasProfiles ? `. Profile: ${activeProfile?.name ?? 'unavailable'}` : ''}" title="Chat options" data-more-pop>
          {#snippet button()}<svg data-more-btn width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><circle cx="3" cy="8" r="1.5"/><circle cx="8" cy="8" r="1.5"/><circle cx="13" cy="8" r="1.5"/></svg>{/snippet}
          <div class="cluster">{@render modes()}</div>
          <JobStrip />
          {#if hasProfiles}{@render profilePicker()}{/if}
        </ChatPop>
      {:else}
      <span class="c-break" aria-hidden="true"></span>
      <span class="c-modes">
        {#if mini}
          <button type="button" class="btn small" aria-label="Expand chat" onclick={onexpand}>Expand</button>
          <button type="button" class="btn small" aria-label="Collapse chat" onclick={oncollapse}>Collapse</button>
        {:else}
          {@render modes()}
        {/if}
      </span>
      {/if}
    </header>

    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="chat-wrap">
    <ol class="chat" bind:this={listEl} bind:clientHeight={listHeight} aria-label="Conversation" tabindex="0" onscroll={onListScroll} data-chat-density={dense ? 'compact' : undefined}>
      {#if pendingRestore}<li class="chat-note"><p class="hint" role="status">Looking for the last chat in this project...</p></li>{/if}
      {#if restoreNote}<li class="chat-note"><p class="note warn slim" role="status">{restoreNote} Choose another session or start a new chat.</p></li>{/if}
      {#if rewindError}<li class="chat-note"><p class="note bad" role="alert">{rewindError}</p></li>{/if}
      {#if switchError}<li class="chat-note"><p class="note bad" role="alert" data-row-error>{switchError}</p></li>{/if}
      {#if rewindNote}<li class="chat-note"><p class="note" role="status">{rewindNote}</p></li>{/if}
      {#if sid && checkpointError}<li class="chat-note"><p class="hint" role="status">Could not load checkpoints: {checkpointError}</p></li>{/if}
      {#if sid && histErr}<li class="chat-note"><p class="note bad" role="alert">The transcript could not be read: {histErr}</p></li>{/if}
      {#if sid && history === null && !histErr}<li class="chat-note"><p class="hint">Loading the transcript...</p></li>{/if}
      {#if sid && history && !history.length && !turns.length}<li class="chat-note"><p class="hint">The transcript is empty.</p></li>{/if}
      {#if acp && !sid}<li class="chat-note"><p class="hint wrap-any">Send a prompt to {acpAgent} in the project sandbox. Chat will open the recorded session.</p></li>
      {:else if !eff && !pendingRestore && !turns.length}<li class="chat-note chat-empty">
        <div class="chat-welcome">
          <StateArt name="chat" />
          <div class="stack tight">
            <h3>How can I help with {projectLabel(ui.project)}?</h3>
            <p class="hint">No messages yet. Choose a prompt to edit, or write your own. A model run starts a recorded session so you can guide it.</p>
          </div>
          <div class="cluster chat-starters" role="group" aria-label="Starter prompts">
            {#each starters as [label, prompt] (label)}
              <button type="button" class="btn small" disabled={!!text || !!need('POST', '/chat') || newChatDisabled} onclick={() => composer?.fillPrompt(prompt)}>{label}</button>
            {/each}
          </div>
        </div>
        <Readiness variant="inline" compact why="Chat answers with a model. Until a usable provider is added, plain messages get an error; slash commands still work." /></li>{/if}
      {#each histRows as m, i (i)}
        <li class="turn hist" data-reverted={m.reverted || undefined}>
          {#if m.reverted && (m.role === 'user' || i === 0 || !histRows[i - 1]?.reverted)}
            <div class="note slim cluster" data-reverted-bar>Reverted{#if canRestore && m.redoable}<button type="button" class="btn ghost small" disabled={sending || streaming} onclick={() => rewind('redo')}>Redo</button>{/if}</div>
          {/if}
          {#if m.role === 'harness_notice'}
            <HarnessNotice record={m.text} at={m.at} />
          {:else if m.role === 'system' && (m.text.startsWith(CORRECTION_PREFIX) || m.text.startsWith(FAILED_PREFIX))}
            <CorrectionNote text={m.text} at={m.at} />
          {:else}
          <div class="msg" data-role={m.role} data-source="transcript">
            {#if dense}<LineHead role={m.role} at={m.at} zen={ui.zen} extra={m.echo ? 'echo: the controller repeated the message, no model reply was generated' : ''} />{:else}
            <div class="m-head"><span class="m-role" title={ui.zen && m.at ? clock(m.at) : undefined}>{m.role}</span>{#if m.at}{#if ui.zen}<time class="sr" datetime={m.at}>{clock(m.at)}</time>{:else}<time class="faint xs" datetime={m.at} title={clock(m.at)}>{relTime(m.at, ui.now)}</time>{/if}{/if}{#if m.echo}<span class="badge plain" data-echo title="The controller repeated the message: no model reply was generated">echo</span>{/if}</div>{/if}
            <div class="m-body">{#if m.interrupted}<span class="badge" data-tone="warn">interrupted</span>{/if}{#if m.delivered}<span class="badge plain" data-delivered>delivered</span>{/if}
              {#if ui.zen}
                {#each zenRuns(m.tools, c => !['approval', 'progress'].includes(c.kind)) as g (g.key)}
                  {#if g.work}
                    {@const tools = g.items.map(x => x.item)}
                    <ZenWork stats={callStats(tools)} images={callImages(tools)}>{#each g.items as x (x.index)}{@render histCall(x.item, m.reverted, nextInput[i])}{/each}</ZenWork>
                  {:else}{@render histCall(g.item, m.reverted, nextInput[i])}{/if}
                {/each}
              {:else}
                {#each toolRuns(m.tools, c => !c.kind && c) as g (g.key)}
                  {#if g.work}<ToolGroup count={g.items.length}>{#each g.items as x (x.index)}{@render histCall(x.item, m.reverted, nextInput[i])}{/each}</ToolGroup>
                  {:else}{@render histCall(g.item, m.reverted, nextInput[i])}{/if}
                {/each}
              {/if}
              {#if ['user', 'steer', 'queued'].includes(m.role)}{#if m.text}<p class="pre-wrap">{redactText(m.text)}</p>{/if}{#if m.attachments?.length}<AttachmentList ids={m.attachments} />{/if}{:else if m.ref}{#if m.reverted}<p class="hint">Interaction from a reverted turn.</p>{:else}<InteractionCard id={m.ref.id} />{/if}{:else if m.role === 'assistant' && !m.text}<!-- Only the parts above were recorded. -->{:else if m.role === 'assistant'}<AnswerText text={m.text} label="assistant message" onaction={blockAction} disabled={m.reverted} answered={nextInput[i]} asked={askedRows.has(i)} />{:else if m.role !== 'tool'}<Markdown text={m.text} label="{m.role} message" />{/if}</div>{#if restoreAt.has(i)}{@render restoreButton(m.turn)}{/if}</div>{' '}
          {/if}
        </li>{#if i === partialAfter}
          <li class="chat-note"><p class="hint xs">Partial reply</p><p class="pre-wrap">{redactText(partialRest)}</p></li>
        {/if}
      {/each}
      {#each turns as t, ti (t.id)}
        <li class="turn" id="turn-{uid}-{t.id}" tabindex="-1" aria-label="Turn {ti + 1}">
          <div class="msg" data-role={t.inputRole || 'user'} data-source="turn">
            {#if dense}<LineHead role={t.inputRole || 'user'} at={t.at} zen={ui.zen} extra="turn {ti + 1}" />{:else}
            <div class="m-head"><span class="m-role" title={ui.zen ? `${clock(t.at)} · turn ${ti + 1}` : undefined}>{t.inputRole || 'user'}</span>{#if ui.zen}<time class="sr" datetime={t.at}>{clock(t.at)}</time>{:else}<time class="faint xs" datetime={t.at} title={clock(t.at)}>{relTime(t.at, ui.now)}</time><span class="faint xs mono">#{ti + 1}</span>{/if}</div>{/if}
            <div class="m-body">{#if t.delivered}<span class="badge plain" data-delivered>delivered</span>{/if}{#if t.input}<p class="pre-wrap">{redactText(t.input)}</p>{/if}{#if t.attachments?.length}<AttachmentList records={t.attachments} />{/if}</div>
          </div>
          {#if t.unknown}
            <div class="msg" data-role="system" data-source="turn">
              {#if dense}<LineHead role="system" at={t.at} zen={ui.zen} />{:else}
              <div class="m-head"><span class="m-role">system</span></div>{/if}
              <div class="m-body"><p class="note warn" role="alert" data-chat-unknown>Outcome unknown: the controller may have accepted this message before the response was lost, so it was not sent again. Check the session to see whether an answer arrived. <button class="btn small" onclick={checkUnknownTurn}>Check the session</button></p></div>
            </div>
          {:else if t.error}
            <div class="msg" data-role="system" data-source="turn">
              {#if dense}<LineHead role="system" at={t.at} zen={ui.zen} />{:else}
              <div class="m-head"><span class="m-role">system</span></div>{/if}
              <div class="m-body"><p class="note bad" role="alert" data-chat-error>The controller refused this message: {t.error}</p>{@render putBackBar(t)}</div>
            </div>
          {:else}
            {@const noModelParts = !t.parts?.some(p => p.kind !== 'harness_notice')}
            {#if t.modelError && noModelParts}
              {#each t.parts ?? [] as p, i (i)}{@render part(t, p, i)}{/each}
            {/if}
            {#if t.modelError && noModelParts && (isBusy(t.text) || isBusy(t.modelError))}
              <div class="msg" data-role="system" data-source="turn" data-model-failed data-model-busy>
                {#if dense}<LineHead role="system" at={t.at} zen={ui.zen} extra="model busy" />{:else}
                <div class="m-head"><span class="m-role">system</span><span class="badge" data-tone="warn" data-model-state="busy"><span class="shape" aria-hidden="true"></span>busy</span>
                  {#each t.commands as c (c)}<span class="badge plain" data-command>{c}</span>{/each}{#each t.skills as s (s)}<span class="badge plain" data-skill>${s}</span>{/each}</div>{/if}
                <div class="m-body"><p class="note warn" role="alert" data-chat-model-error data-chat-busy><b>Model busy.</b> {redactText(t.modelError)}</p>
                  <p class="hint xs">The provider is at its concurrency cap, so the controller did not start this request. Send the message again when a request finishes, choose another model with the model name under the message box, or change the cap in Control Center, Providers.</p>
                  <div class="cluster" data-model-help><button class="btn small" onclick={() => goTo('settings:providers')}>Open Control Center, Providers</button></div>{@render putBackBar(t)}</div>
              </div>
            {:else if t.modelError && noModelParts}
              {@const noProvider = ready.known && modelStep(ready) && !modelStep(ready).done}
              <div class="msg" data-role="system" data-source="turn" data-model-failed>
                {#if dense}<LineHead role="system" at={t.at} zen={ui.zen} extra="no reply" />{:else}
                <div class="m-head"><span class="m-role">system</span><span class="badge" data-tone="bad" data-model-state="error"><span class="shape" aria-hidden="true"></span>no reply</span>
                  {#each t.commands as c (c)}<span class="badge plain" data-command>{c}</span>{/each}{#each t.skills as s (s)}<span class="badge plain" data-skill>${s}</span>{/each}</div>{/if}
                <div class="m-body"><p class="note bad" role="alert" data-chat-model-error><b>No model answered.</b> {redactText(t.modelError)}</p>
                  <p class="hint xs">The controller made no reply, so none is shown. {#if modelOpts.length}Choose another model or route with the model name under the message box, or check Providers and Model routes in Control Center.{:else if noProvider}Add a model provider in Control Center, then send the message again.{:else}No model or route is available to select. Check Providers and Model routes in Control Center.{/if}</p>
                  <div class="cluster" data-model-help>{#if noProvider}<button class="btn small primary" onclick={() => goTo('settings:providers')}>Add a model provider</button>{:else}<button class="btn small" onclick={() => goTo('settings:agents')}>Open Control Center, Agents</button>
                    <button class="btn small" onclick={() => goTo('settings:providers')}>Open Control Center, Providers</button>{/if}</div>
                  {#if t.text.trim() && t.text.trim() !== t.modelError.trim()}<details class="disclosure"><summary>Text the controller sent with the error</summary><div class="dbody"><pre aria-label="Controller text">{redactText(t.text)}</pre></div></details>{/if}{@render putBackBar(t)}</div>
              </div>
            {:else if t.parts?.length || t.streaming || t.stopped || t.interrupted || t.streamError || t.text.trim()}
              {@const mi = modelInfo(t)}
              <div class="msg" data-role="assistant" data-source="turn" data-streaming={t.streaming ? 'true' : undefined} data-stopped={t.stopped ? 'true' : undefined} aria-busy={t.streaming}>
                {#if dense}<LineHead role="assistant" at={t.at} zen={ui.zen} extra={mi.state === 'echo' ? 'echo' : mi.text} />{:else}
                <div class="m-head"><span class="m-role" title={ui.zen ? [clock(t.at), mi.state === 'echo' ? '' : mi.text].filter(Boolean).join(' · ') : undefined}>assistant</span>{#if ui.zen}<time class="sr" datetime={t.at}>{clock(t.at)}</time>{:else}<time class="faint xs" datetime={t.at} title={clock(t.at)}>{relTime(t.at, ui.now)}</time>{/if}
                  {#if t.streaming}<span class="badge" data-tone="info" data-stream-state="streaming"><span class="shape" aria-hidden="true"></span>streaming</span>
                  {:else if t.stopped && !t.done}<span class="badge" data-tone="warn" data-stream-state="stopped"><span class="shape" aria-hidden="true"></span>stopped</span>
                  {:else if mi.state === 'echo'}<span class="badge plain" data-echo data-model-state="echo" title={mi.text}>echo</span>
                  {:else if (!t.streamError || t.done) && !ui.zen}<span class="badge wrap m-model" data-tone={mi.state === 'model' ? 'ok' : 'unknown'} data-model-state={mi.state} data-model title={mi.text}><span class="shape" aria-hidden="true"></span>{mi.state === 'model' ? 'model ' : mi.state === 'unknown' ? 'model ' : ''}{mi.label}</span>{/if}
                  {#each t.commands as c (c)}<span class="badge plain" data-command>{c}</span>{/each}{#each t.skills as s (s)}<span class="badge plain" data-skill>${s}</span>{/each}</div>{/if}
                <div class="m-body">
                  {#if ui.zen}
                    {#each zenParts(t.parts, t.streaming) as g (g.key)}
                      {#if g.work}{@const asks = asksIn(g.items.map(x => x.item)).filter(a => a.part.kind === 'interaction' ? a.part.state === 'pending' : !a.part.orphan)}
                        <ZenWork stats={g.stats} images={callImages(g.items.map(x => x.item).filter(p => p.kind === 'tool' && p.state !== 'pending'))} pinned={asks.length ? zenAsks : null} pinnedArg={asks}>
                          {#each g.items as x (x.index)}{@render part(t, x.item, x.index)}{/each}</ZenWork>
                      {:else}{@render part(t, g.item, g.index)}{/if}
                    {/each}
                  {:else}
                    <LiveToolParts owner={t} renderPart={part} />
                  {/if}
                  {#if t.streaming && !lastIsText(t) && !(ui.zen && t.parts?.length) && !t.parts?.some(p => (p.kind === 'thinking' && p.endedAt === null) || (p.kind === 'tool' && p.state === 'pending') || (p.kind === 'interaction' && p.state === 'pending') || (p.kind === 'subagent' && p.status === 'running'))}<p class="hint xs wait" role="status" data-waiting><span class="dots" aria-hidden="true"><i></i><i></i><i></i></span> Waiting for the model...</p>{/if}
                  {#if t.streaming && lastIsText(t)}<span class="caret" aria-hidden="true" data-caret></span>{/if}
                  {#if t.modelError}
                    {#if isBusy(t.text) || isBusy(t.modelError)}<p class="note warn" role="alert" data-chat-model-error data-chat-busy><b>Model busy.</b> {redactText(t.modelError)}</p>
                    {:else}<p class="note bad" role="alert" data-chat-model-error><b>No model answered.</b> {redactText(t.modelError)}</p>{/if}
                  {/if}
                  {#if t.streamError}<p class="note bad" role="alert" data-stream-error>{t.streamError}</p>{/if}
                  {#if t.interrupted}<p class="hint xs" data-interrupted>Interrupted by the operator.</p>{/if}
                  {#if t.stopped && t.stopVia === 'controller'}<p class="hint xs" data-stopped-note data-stop-via="controller">Stopped by you. The controller stopped the run and its subagents; what arrived is kept.</p>
                  {:else if t.stopped}<p class="hint xs" data-stopped-note>Stopped by you. What arrived is kept{t.done ? '' : '; the controller may still finish the run, but this page no longer listens'}.</p>{/if}
                  {@render putBackBar(t)}
                  {#if dense && (t.streaming || (t.stopped && !t.done) || mi.state === 'echo' || t.commands?.length || t.skills?.length)}<div class="cl-tags" data-line-tags>
                    {#if t.streaming}<span class="badge" data-tone="info" data-stream-state="streaming"><span class="shape" aria-hidden="true"></span>streaming</span>
                    {:else if t.stopped && !t.done}<span class="badge" data-tone="warn" data-stream-state="stopped"><span class="shape" aria-hidden="true"></span>stopped</span>
                    {:else if mi.state === 'echo'}<span class="badge plain" data-echo data-model-state="echo" title={mi.text}>echo</span>{/if}
                    {#each t.commands as c (c)}<span class="badge plain" data-command>{c}</span>{/each}{#each t.skills as s (s)}<span class="badge plain" data-skill>${s}</span>{/each}</div>{/if}
                  {#if t.recordingStarted}<p class="note info slim" role="status" data-recording-started title={typeof t.recordingStarted === 'string' ? `Session ${t.recordingStarted}` : undefined}>{recordingNote(t)}</p>{/if}
                </div>{#if !t.streaming}{@render restoreButton(t.messageIndex)}{/if}</div>
            {/if}
            {#snippet turnTool(tool)}
              {@const legacy = tool.ok === null && /bytes of output$/.test(tool.output)}
              <div class="msg" data-role="tool" data-source="turn" data-tool={tool.name} data-ok={String(tool.ok)}>
                {#if dense}<LineHead role="tool" at={t.at} zen={ui.zen} extra="{tool.ok === true ? 'succeeded' : tool.ok === false ? 'failed' : 'ran'}{tool.truncated ? ', truncated by the controller' : ''}" />{:else}
                <div class="m-head"><span class="m-role">tool</span>
                  <span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>@{tool.name}</span>
                  <span class="badge" data-tone={tool.ok === true ? 'ok' : tool.ok === false ? 'bad' : 'info'} data-tool-status><span class="shape" aria-hidden="true"></span>{tool.ok === true ? 'succeeded' : tool.ok === false ? 'failed' : 'ran'}</span>
                  {#if tool.truncated}<span class="badge" data-tone="warn" data-truncated>truncated by the controller</span>{/if}</div>{/if}
                <div class="m-body" data-tool-output>
                  <ToolCallRow call={{name: tool.name, args: tool.args, output: tool.output, truncated: tool.truncated}} phase={tool.ok === false ? 'error' : 'done'} truncLimit="1200" {cardTitle} />
                  {#if legacy}<p class="hint xs">This controller reports only a byte count, not the tool's own output.</p>{/if}
                </div>
              </div>
            {/snippet}
            {#if ui.zen && t.tools.length}<div class="msg" data-role="tool" data-source="turn" data-zen-tools><div class="m-body"><ZenWork stats={workStats(t.tools.map(x => ({kind: 'tool', state: x.ok === false ? 'error' : 'done', output: x.output})))} images={callImages(t.tools)}>{#each t.tools as tool, k (k)}{@render turnTool(tool)}{/each}</ZenWork></div></div>
            {:else}
              {#each toolRuns(t.tools, tool => tool) as g (g.key)}
                {#if g.work}<ToolGroup count={g.items.length}>{#each g.items as x (x.index)}{@render turnTool(x.item)}{/each}</ToolGroup>
                {:else}{@render turnTool(g.item)}{/if}
              {/each}
            {/if}
            {#if visibleActions(t.actions).length}
              <div class="msg actions" data-role="system" data-source="turn">
                {#if dense}<LineHead role="actions" at={t.at} zen={ui.zen} extra="applied by the controller" />{:else}
                <div class="m-head"><span class="m-role">actions</span><span class="faint xs">applied by the controller</span></div>{/if}
                <div class="m-body">
                  <ul class="plain stack tight" aria-label="Orchestrator actions">
                    {#each visibleActions(t.actions) as a, k (k)}
                      {@const info = actionInfo(a)}{@const ri = visibleActions(t.actions).slice(0, k).filter(x => x.type === 'run_tool').length}{@const st = actionStatus(a, t.tools, ri)}{@const rk = 'act:' + t.id + ':' + k}
                      <li data-action={info.type}>
                        <details class="disclosure">
                          <summary><span class="badge" data-tone={tone(info.tone)}><span class="shape" aria-hidden="true"></span>{info.title}</span> <span class="badge" data-tone={tone(st.tone)} data-status={st.label}>{st.label}</span> <span class="truncate">{info.detail}</span></summary>
                          <div class="dbody">
                            <p class="hint">{#if info.type === 'run_tool'}The tool result is in the tool message above.{:else}The controller applies this itself and does not report whether it worked. Check the board or the session for the result.{/if}</p>
                            <div class="tc-raw-bar"><button type="button" class="btn small ghost" aria-pressed={!!rawOn[rk]} data-raw-toggle onclick={() => (rawOn[rk] = !rawOn[rk])}>Raw</button></div>
                            {#if rawOn[rk]}<pre aria-label="{info.title} as returned" data-raw-action>{redactText(info.json)}</pre>{/if}
                            {#if info.type === 'ask_approval'}<div><button class="btn small" onclick={() => { ui.view = 'settings'; ui.cc = 'permissions'; }}>Open tool permissions</button></div>{/if}
                            {#if ['dispatch', 'ready_card', 'create_card'].includes(info.type)}<div><button class="btn small" onclick={() => (ui.view = 'board')}>Open the board</button></div>{/if}
                          </div>
                        </details>
                      </li>
                    {/each}
                  </ul>
                </div>
              </div>
            {/if}
          {/if}
        </li>
      {/each}
    </ol>
    <!-- 2.10: Jump to latest never floats over the transcript. It has a row over the message box, or one under a read-only transcript. -->
    {#if !follow && reviewerSession}<div class="jump-row">{@render jump()}</div>{/if}
    </div>

    {#if acp}
      {#if acpError}<p class="note warn slim wrap-any" role="alert">{acpError}</p>{/if}
      {#if sessErr}<p class="note bad slim wrap-any" role="alert">Could not refresh the session: {sessErr}</p>{/if}
      {#if continuation === 'unsupported'}<p class="hint" role="status">This ACP agent does not support continuation. Start a new chat.</p>
      {:else if sid && continuation !== 'ready'}<p class="hint" role="status">{!sel || liveSession(sel) ? 'Following the ACP session…' : 'This ACP session cannot continue. Start a new chat.'}</p>{/if}
      {#if acpNeed}<RoleNeed need={acpNeed} role="operator" what="ACP prompts" />{/if}
    {:else if modelErr}<p class="note bad slim c-model-err" role="alert" data-model-error>The model choices could not be fully loaded. {modelErr}</p>{/if}
    {#if parentOf}<div class="note info slim cluster c-child" role="status" data-child-session>Subagent session: read-only. Continue in the parent chat.
      <button type="button" class="btn small" data-open-parent onclick={() => selectSession(parentOf)}>Open the parent chat</button></div>{/if}
    {#if detached}<p class="hint xs" class:run-note={!recoveryError} role="status">{recoveryError ? `Could not refresh the run: ${recoveryError} Retrying…` : 'Following the recorded run. Enter queues a message.'}</p>{/if}
    {#if stopErr}<p class="note {outcomeUnknown(stopErr) ? 'warn' : 'bad'} slim" role="alert" data-stop-error>{stopErr}</p>{/if}
    {#if injectErr}<p class="note bad slim" role="alert" data-inject-error>{injectErr}</p>{/if}
    {#if mini && !reviewerSession}<MiniContext bind:this={miniContext} />{/if}
    {#if reviewerSession}<p class="note info slim" role="status">Reviewer session: read-only transcript.</p>
    {:else}<ChatComposer bind:this={composer} draft={promptDraft} {unrecorded} bind:text sid={eff} historyScope={scope || uid} agents={agentSugg} {stopping} locked={pendingRestore || restoring ? 'Opening the last chat...' : parentOf ? 'Subagent session: read-only. Continue in the parent chat.' : cardRun ? 'Guide this run from the card inspector.' : ''} project={ui.project} specialist={specialist ? activeProfile.name : ''} commands={specialist ? [] : commands} skills={scopedSkills} tools={specialist ? [] : tools} sending={sending || (reading && streamKey !== key)} streaming={detached || (reading && streamKey === key)} onstop={stop} oninject={inject} {guidanceSession} {queueRevision} jump={follow ? null : jump} onsend={send} onslash={specialist ? undefined : loadCommands}
      {acp} {mini} sendDisabled={checking || (acp && (blocked || acpUnavailable))} onstart={startSession} {cmdErr} {cmdLoading} {skillErr} {toolErr} {picker} {meter} />
    {/if}
    {#if profilePrompt}<Dialog title={`Switch to ${profilePrompt.label}?`} onclose={() => finishSwitch(false)}>
      <p>The transcript stays. The next turn uses the selected profile’s memory, skills and secret grants.</p>
      {#snippet foot()}<button class="btn primary" onclick={() => finishSwitch(true)}>Switch profile</button><button class="btn" onclick={() => finishSwitch(false)}>Cancel</button>{/snippet}
    </Dialog>{/if}
  </section>
</div>
{/if}
