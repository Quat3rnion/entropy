// 3.07: a read that many events ask for (a context meter re-reads spend after each streamed measurement). The first request reads at once.
// Requests during a read, or within `interval` ms of the last start, share one trailing read. That read starts after the last request,
// so the final value is always read; it never runs more than once per interval and never two at a time. cancel() aborts the read in flight
// and closes the reader. read(signal) returns a promise; its errors are the caller's to handle.
export function coalesced(read, {interval = 2000, now = () => Date.now(), setTimer = setTimeout, clearTimer = clearTimeout} = {}) {
  let last = -Infinity, ctl = null, timer = null, pending = false, closed = false;
  function run() {
    timer = null; pending = false; last = now();
    const c = ctl = new AbortController();
    let p; try { p = Promise.resolve(read(c.signal)); } catch (e) { p = Promise.reject(e); }
    p.catch(() => {}).finally(() => { if (ctl !== c) return; ctl = null; if (pending) schedule(); });
  }
  function schedule() {
    if (closed || timer) return;
    const wait = last + interval - now();
    if (wait <= 0) run(); else timer = setTimer(run, wait);
  }
  return {
    request() { if (closed) return; if (ctl) pending = true; else schedule(); },
    cancel() { closed = true; pending = false; if (timer) clearTimer(timer); timer = null; ctl?.abort(); ctl = null; }
  };
}
