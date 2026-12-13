// Move focus among visible entries. A repeated letter cycles matches; typing never opens an entry.
export function pathTypeahead() {
  let prefix = '', last = 0;
  return (event, names, current) => {
    if (event.key.length !== 1 || event.key === ' ' || event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return -1;
    const now = performance.now(), letter = event.key.toLocaleLowerCase();
    prefix = now - last < 700 ? prefix + letter : letter;
    last = now;
    const cycle = [...prefix].every(c => c === letter);
    for (let step = 0; step < names.length; step++) {
      const index = (Math.max(0, current + Number(cycle)) + step) % names.length;
      if (names[index].toLocaleLowerCase().startsWith(cycle ? letter : prefix)) return index;
    }
    return -1;
  };
}
