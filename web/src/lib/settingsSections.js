// Control Center sections, shared by the Control Center page and the command palette (2.13).
// Every group says whose setting it is: [name, scope, why, [[section id, label], ...]].
export const CC_GROUPS = [
  ['Controller', 'Global', 'These settings belong to the controller and apply to every project.', [['health', 'Health'], ['updates', 'Updates'], ['security', 'Security'], ['pairing', 'Connect a phone'], ['auth', 'Access'], ['notifications', 'Notifications'], ['messaging', 'Messaging'], ['usage', 'Usage'], ['runtime', 'Runtime'], ['resources', 'Resource guard'], ['lsp', 'Language servers'], ['plugins', 'Plugins']]],
  ['Models and agents', 'Global and project', 'Providers and tool permissions are global. Projects can override agents and opt out of automatic names.', [['providers', 'Providers'], ['naming', 'Session naming'], ['agents', 'Agents'], ['permissions', 'Tool permissions']]],
  ['Project', 'Project', 'These settings belong to the open project.', [['location', 'Project location'], ['project', 'Project workflow'], ['forge-activity', 'Forge activity'], ['environments', 'Environments'], ['spending', 'Spending limits'], ['profiles', 'Profiles'], ['schedules', 'Schedules']]],
  ['This browser', 'Browser only', 'These live in this browser or this tab. The controller does not keep them.', [['display', 'Display'], ['receipts', "This tab's action log"]]]
];
export const CC_SECTIONS = CC_GROUPS.flatMap(([group, , , items]) => items.map(([id, label]) => ({id, label, group})));

// Panels in a section, by the id of their heading. Panels mount on demand, so DOM search cannot find them.
// [heading id, label, section id, extra search words]
export const CC_SUBSECTIONS = [
  ['s2-h', 'Log redaction policy', 'security', 'secrets masking'],
  ['p-h', 'Publication policy', 'project', 'publish merge'],
  ['project-plan-mode', 'Plan mode', 'project', ''],
  ['auto-triage-heading', 'Automatic triage', 'project', ''],
  ['auto-dispatch-heading', 'Auto-dispatch', 'project', 'automatic dispatch'],
  ['auto-retry-heading', 'Automatic retry', 'project', 'auto-retry blocked failed checks attempts'],
  ['worker-sandbox-heading', 'Worker sandbox', 'project', 'isolation container'],
  ['project-reviewer-heading', 'Adversarial reviewer', 'project', 'review'],
  ['repo-map-settings', 'Repository map', 'project', 'budget tokens'],
  ['run-budget-settings', 'Run budget', 'project', 'turns minutes cost'],
  ['us2-h', 'Usage of one session', 'usage', ''],
  ['ct-h', 'Custom themes', 'display', 'colors']
];

// Search words of a section. Subsection labels and words count too, so a search for a panel finds its section.
const TOPICS = {
  health: 'latency polling thresholds', updates: 'version release', security: 'trust connection log redaction',
  pairing: 'mobile QR', auth: 'sign-in login password users roles owner', notifications: 'inbox unread',
  messaging: 'channels', usage: 'tokens cost prices export session', runtime: 'workers concurrency',
  resources: 'memory CPU disk', lsp: 'LSP diagnostics', plugins: 'extensions',
  providers: 'API keys OAuth model catalog', agents: 'models skills', permissions: 'allow deny ask rules',
  naming: 'automatic chat session names titles small model provider project',
  location: 'directory repository SSH', project: 'publication policy review sandbox plan mode',
  'forge-activity': 'feed', environments: 'variables', spending: 'daily cost limits', profiles: 'memory skills',
  schedules: 'interval daily prompt', display: 'theme dark light density compact chat fireworks sounds volume',
  receipts: 'history actions'
};
// Project workflow is one long page of panels, so its search words include them (run budget, repository map, ...).
const subWords = id => CC_SUBSECTIONS.filter(s => s[2] === id).map(([, label, , words]) => `${label} ${words}`).join(' ');
export const sectionTopics = id => `${TOPICS[id] ?? ''} ${id === 'project' ? subWords(id) : ''}`.trim();

// The subsection of `section` that a search names, or undefined. Every term must be in the section or the panel, and at least
// one term must be in the panel itself, so a search for the section alone still lands on the section.
export function subsectionFor(section, terms) {
  const own = CC_SUBSECTIONS.filter(s => s[2] === section);
  const label = CC_SECTIONS.find(s => s.id === section)?.label ?? '';
  return own.find(([, sub, , words]) => {
    const panel = `${sub} ${words}`.toLowerCase();
    return terms.some(term => panel.includes(term)) && terms.every(term => `${label.toLowerCase()} ${panel}`.includes(term));
  })?.[0];
}

// Move keyboard focus to a section panel, or to one of its subsections. A heading without a tab stop gets tabindex -1 first.
export function focusSection(section, heading) {
  const target = heading ?? (section === 'updates' ? 'updates-heading' : undefined);
  const el = (target && document.getElementById(target)) || document.getElementById('cc-panel');
  if (!el) return false;
  if (!el.hasAttribute('tabindex')) el.setAttribute('tabindex', '-1');
  el.focus({preventScroll: true});
  el.scrollIntoView({block: 'start'});
  return true;
}
