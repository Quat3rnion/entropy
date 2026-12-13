import {api} from './api.js';

// The controller returns one inventory per project/profile, not per tool.
const cache = new Map(), watchers = new Map();
export function readCatalogue(path) {
  if (!cache.has(path)) {
    const request = api(path).catch(error => {
      if (cache.get(path) === request) cache.delete(path);
      throw error;
    });
    cache.set(path, request);
  }
  return cache.get(path);
}
export function watchCatalogue(path, fn) {
  if (!watchers.has(path)) watchers.set(path, new Set());
  const set = watchers.get(path);
  set.add(fn);
  return () => { set.delete(fn); if (!set.size) watchers.delete(path); };
}
export function retryCatalogue(path) {
  cache.delete(path);
  watchers.get(path)?.forEach(fn => fn());
}
export function invalidateCatalogue(project) {
  for (const path of new Set([...cache.keys(), ...watchers.keys()])) {
    if (!project || new URLSearchParams(path.split('?')[1]).get('project') === project) retryCatalogue(path);
  }
}
