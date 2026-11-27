import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';
import { live } from './lib/live.svelte';
import { initTheme } from './lib/theme.svelte';

initTheme();
live.start();

const target = document.getElementById('app');
if (!target) throw new Error('#app ontbreekt in index.html');

export default mount(App, { target });
