import { definePlugin } from '../wasm.ts';
import { demo } from './demo.ts';

export const { setup, handle } = definePlugin(demo);
