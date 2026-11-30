import { mount } from 'svelte';
import '@fontsource-variable/archivo/wdth.css';
import './app.css';
import App from './App.svelte';
import { auth } from './lib/auth.svelte';

// The dashboard (and its live socket) starts once the server confirmed who we are.
void auth.check();

const target = document.getElementById('app');
if (!target) throw new Error('#app is missing from index.html');

export default mount(App, { target });
