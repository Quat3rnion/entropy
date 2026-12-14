<script module>
  const paths = {
    board: 'M2 3h16v14H2z M7 3v14 M13 3v14',
    plans: 'M3 5l1.5 1.5L7 3 M10 5h7 M3 12l1.5 1.5L7 10 M10 12h7 M10 16h5',
    chat: 'M3 3h14v11H8l-5 4z M6 7h8 M6 10h5',
    queue: 'M3 5h14 M3 10h10 M3 15h6 M14 12l3 3-3 3',
    activity: 'M2 10h4l3-7 3 14 2-7h4',
    projects: 'M2 5h6l2 2h8v10H2z M2 9h16',
    recipes: 'M4 2h12v16H4z M7 6h6 M7 10h6 M7 14h3',
    hosts: 'M2 3h16v6H2z M2 11h16v6H2z M5 6h1 M5 14h1',
    skills: 'M10 2l2.4 5.6L18 10l-5.6 2.4L10 18l-2.4-5.6L2 10l5.6-2.4z',
    files: 'M4 2h8l4 4v12H4z M12 2v5h4 M7 10h6 M7 14h4',
    terminal: 'M3 5l5 5-5 5 M10 15h7',
    git: 'M5 3v11 M5 13c0-5 10-1 10-7 M5 14a2 2 0 1 0 .01 0 M15 2a2 2 0 1 0 .01 0',
    gitlab: 'M5 6v8 M5 2a2 2 0 1 0 .01 0 M5 14a2 2 0 1 0 .01 0 M15 14a2 2 0 1 0 .01 0 M15 14V7q0-3-3-3h-2l2 2 M10 4l2-2',
    knowledge: 'M2 4q4-2 8 1 4-3 8-1v12q-4-2-8 1-4-3-8-1z M10 5v12',
    memory: 'M5 5h10v10H5z M8 2v3 M12 2v3 M8 15v3 M12 15v3 M2 8h3 M2 12h3 M15 8h3 M15 12h3 M8 8h4v4H8z',
    mcp: 'M10 2a2 2 0 1 0 .01 0 M4 14a2 2 0 1 0 .01 0 M16 14a2 2 0 1 0 .01 0 M10 6v4 M4 14v-4h12v4',
    plugins: 'M7 2v5 M13 2v5 M4 7h12v2a6 6 0 0 1-12 0z M10 15v3',
    sessions: 'M2 3h16v14H2z M5 7l3 3-3 3 M10 13h5',
    conversations: 'M2 3h12v9H6l-4 3z M17 7h1v11l-4-3H9',
    workstations: 'M2 3h16v11H2z M10 14v3 M6 17h8',
    stats: 'M3 2v15h15 M7 13V8 M11 13V4 M15 13v-3',
    settings: 'M2 6h3 M9 6h9 M7 4a2 2 0 1 0 .01 0 M2 14h9 M15 14h3 M13 12a2 2 0 1 0 .01 0',
    star: 'M10 2l2.5 5.2 5.6.8-4.1 4 .9 5.6-4.9-2.7-4.9 2.7L6 12 1.9 8l5.6-.8z',
    sidebar: 'M2 3h16v14H2z M8 3v14 M5 6v1 M5 10v1',
    more: 'M3 10a1 1 0 1 0 .01 0 M10 10a1 1 0 1 0 .01 0 M17 10a1 1 0 1 0 .01 0'
  };
</script>
<script>
  let {name, filled = false} = $props();
</script>
<svg width="18" height="18" viewBox="0 0 20 20" aria-hidden="true" focusable="false" fill={filled ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
  <path d={paths[name]} />
</svg>
