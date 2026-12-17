import {readFileSync} from 'node:fs';
import {needOf} from '../../src/lib/auth.js';

export const {roles} = JSON.parse(readFileSync(new URL('../../../target/entropy-contracts/controller-route-hints.json', import.meta.url)));
export const roleNeed = (role, method, path) => needOf({required: true, route_hints: roles[role].hints}, method, path);

// Assert the least accepted role using the hints of all four roles.
export const requiredRole = (method, path) =>
  ['viewer', 'operator', 'admin', 'owner'].find(role => !roleNeed(role, method, path));
