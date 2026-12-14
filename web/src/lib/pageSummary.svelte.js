// Read local page state only while a mini chat needs it. Do not cache its contents.
let current = $state.raw(null);
export const inspector = $state({open: false});

export function pageSummary(view, read) {
  $effect(() => {
    const source = {view, read};
    current = source;
    return () => { if (current === source) current = null; };
  });
}

export function summaryFor(view) {
  return current?.view === view ? current.read() : {};
}
