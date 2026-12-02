<script>
  // M7.34: the family icon of a tool call row. 16px line icons drawn with currentColor; the row colours them with the family accent.
  // Decorative: the row's label names the tool, so the icon is hidden from assistive technology.
  let {name = 'tool'} = $props();
  const P = {
    file: 'M4 1.5h5l3 3V14.5H4z M9 1.5v3h3',
    edit: 'M2.5 13.5l1-3.5 7-7 2.5 2.5-7 7z M9.5 4l2.5 2.5',
    term: 'M1.5 2.5h13v11h-13z M4 6l2.5 2L4 10 M8 10.5h4',
    branch: 'M4.5 2v12 M4.5 10c0-3 7-2 7-5 M11.5 2.5a1.5 1.5 0 1 1 0 .1 M4.5 13.5a1.5 1.5 0 1 1 0 .1',
    forge: 'M4 5v6 M12 5v1a3 3 0 0 1-3 3H8 M10 4l2-2 2 2 M4 2a1.5 1.5 0 1 0 0 3 1.5 1.5 0 1 0 0-3 M4 11a1.5 1.5 0 1 0 0 3 1.5 1.5 0 1 0 0-3',
    globe: 'M8 1.5a6.5 6.5 0 1 0 .01 0z M1.5 8h13 M8 1.5c-2.5 3-2.5 10 0 13 M8 1.5c2.5 3 2.5 10 0 13',
    window: 'M1.5 2.5h13v11h-13z M1.5 5.5h13 M3.5 4h.1 M5.5 4h.1',
    board: 'M1.5 2.5h13v11h-13z M6 2.5v11 M10.5 2.5v11',
    book: 'M2 2.5h4.5a1.5 1.5 0 0 1 1.5 1.5v10a1.5 1.5 0 0 0-1.5-1.5H2z M14 2.5H9.5A1.5 1.5 0 0 0 8 4v10a1.5 1.5 0 0 1 1.5-1.5H14z',
    ask: 'M2 2.5h12v8.5H7l-3.5 3v-3H2z M6.5 5.5a1.5 1.5 0 1 1 2 1.4c-.4.2-.5.5-.5.9 M8 9.3h.01',
    plug: 'M5.5 1.5v3.5 M10.5 1.5v3.5 M3.5 5h9v2.5a4.5 4.5 0 0 1-9 0z M8 12v2.5',
    image: 'M1.5 2.5h13v11h-13z M1.5 11l4-4 3 3 2-2 4 4 M10.5 5.5h.01',
    tool: 'M9.5 2a3.5 3.5 0 0 0-3.3 4.6L1.8 11a1.5 1.5 0 0 0 2.2 2.2l4.4-4.4A3.5 3.5 0 0 0 13.4 5L11 7.4 8.6 5 11 2.6A3.5 3.5 0 0 0 9.5 2z',
  };
</script>

<svg class="tc-ico" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" focusable="false" data-icon={name}><path d={P[name] ?? P.tool} fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" /></svg>
