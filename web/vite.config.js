import {defineConfig} from 'vite';
import {svelte} from '@sveltejs/vite-plugin-svelte';

const proxy = {'/api': process.env.ENTROPY_CONTROLLER || 'http://127.0.0.1:8080'};
export default defineConfig({plugins: [svelte()], server: {proxy}, preview: {proxy}});
