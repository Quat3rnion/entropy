// Provider capabilities (M7.20). Pure functions: no fetch, no DOM.
// The controller treats a provider as capable when its `models` array holds the literal marker "capability:<key>"
// (provider_capabilities.rs, capable_providers). A capable provider must also be enabled, have an endpoint and a usable credential.
import {keepAuth} from './management.js';

export const CAPABILITIES = [
  {key: 'web_search', label: 'Web search', tool: 'provider_web_search', protocols: ['gemini'], what: 'grounded Google search with citation links'},
  {key: 'image_generate', label: 'Image generation', tool: 'provider_image_generate', protocols: ['gemini', 'openai'], what: 'new images from a prompt'},
  {key: 'image_edit', label: 'Image editing', tool: 'provider_image_edit', protocols: ['gemini', 'openai'], what: 'changes to an image from the workspace'}
];
export const marker = key => `capability:${key}`;
export const isMarker = m => typeof m === 'string' && m.startsWith('capability:');
// Discovered model IDs only: the markers are configuration, not models, and must never be offered as a model choice.
export const discoveredModels = models => (Array.isArray(models) ? models.filter(m => typeof m === 'string' && m && !isMarker(m)) : []);
export const markedKeys = models => CAPABILITIES.map(c => c.key).filter(k => (Array.isArray(models) ? models : []).includes(marker(k)));
// The protocol the controller stored.
export const capProtocol = p => (p?.protocol === 'anthropic' ? 'anthropic' : p?.protocol === 'gemini' ? 'gemini' : 'openai');
export const supportedCaps = p => CAPABILITIES.filter(c => c.protocols.includes(capProtocol(p)));
export const hasCapabilities = p => supportedCaps(p).length > 0;
// PUT /api/providers/:id replaces the whole record, so the body is the record as read, with the stored auth handed back unchanged,
// the discovered IDs kept in their order and the chosen markers appended.
export function capabilityPayload(p, keys) {
  const allowed = new Set(supportedCaps(p).map(c => c.key));
  return {...p, auth: keepAuth(p.auth), models: [...discoveredModels(p.models), ...CAPABILITIES.map(c => c.key).filter(k => keys.includes(k) && allowed.has(k)).map(marker)]};
}
export const sameKeys = (a, b) => [...a].sort().join(',') === [...b].sort().join(',');
// What agents can call because of a marking: a capability tool runs only when its provider is enabled and has a working credential.
export function capabilityEffect(p, keys, authStatus) {
  const tools = CAPABILITIES.filter(c => keys.includes(c.key)).map(c => c.tool);
  const credential = authStatus?.status === 'present' || authStatus?.status === 'not_required';
  const blockers = [!p?.enabled ? 'the provider is disabled' : '', !p?.endpoint ? 'it has no endpoint' : '', authStatus && !credential ? 'its credential is not usable' : ''].filter(Boolean);
  return {tools, live: tools.length > 0 && !blockers.length, blockers};
}
// The controller's model refresh REPLACES `models` with what the endpoint lists (controller.rs refresh_provider_models), which drops the
// markers. The page puts them back with one PUT after a refresh; this says whether that is needed.
export const markersLost = (before, after) => markedKeys(before?.models).filter(k => !markedKeys(after?.models).includes(k));
