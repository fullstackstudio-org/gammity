import { mount } from 'svelte';
// Self-hosted fonts (no external requests): Barlow for the interface, Barlow Condensed for channel names.
import '@fontsource/barlow/latin-400.css';
import '@fontsource/barlow/latin-500.css';
import '@fontsource/barlow/latin-600.css';
import '@fontsource/barlow-condensed/latin-500.css';
import '@fontsource/barlow-condensed/latin-600.css';
import '@fontsource/barlow-condensed/latin-700.css';
import './app.css';
import App from './App.svelte';
import { auth } from './lib/auth.svelte';
import { initTheme } from './lib/theme.svelte';

initTheme();
// The dashboard (and its live socket) starts once the server confirmed who we are.
void auth.check();

const target = document.getElementById('app');
if (!target) throw new Error('#app is missing from index.html');

export default mount(App, { target });
