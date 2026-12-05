import {api, enc} from './api.js';
import {connectedName} from './forge.js';

export async function forgeSource(project) {
  let source;
  try { source = await api(`/projects/${enc(project)}/forge/source`); }
  catch (e) { if (e.status === 404) return null; throw e; } // Pre-source controllers use the GitLab settings.
  const c = source?.connected;
  if (c != null && (!connectedName(c.forge) || ![c.instance, c.repository, c.repository_key].every(v => typeof v === 'string' && v.trim()))) {
    throw new Error('The controller did not report a supported forge and repository.');
  }
  return source;
}
