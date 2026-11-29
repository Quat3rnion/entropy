import {mount} from 'svelte';
import '@fontsource-variable/ibm-plex-sans/wght.css';
import App from './App.svelte';
import './style.css';

mount(App, {target: document.getElementById('app')});
