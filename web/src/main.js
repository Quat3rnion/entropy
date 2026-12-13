import {mount} from 'svelte';
import '@fontsource-variable/ibm-plex-sans/wght.css';
import App from './App.svelte';
import './styleStart.css';
import './style.css';
import './styleEnd.css';

mount(App, {target: document.getElementById('app')});
