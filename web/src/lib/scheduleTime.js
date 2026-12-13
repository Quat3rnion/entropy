const local = new Intl.DateTimeFormat(undefined, {dateStyle: 'medium', timeStyle: 'long'});

export function localAndUtc(iso) {
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return 'Time unavailable';
  const utc = /(?:Z|\+00:00)$/.test(iso) ? iso.replace(/\+00:00$/, 'Z') : new Date(ms).toISOString();
  return `Local: ${local.format(ms)} · UTC: ${utc.replace('T', ' ')}`;
}

export function nextDaily(time, now) {
  if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(time)) return '';
  const date = new Date(now);
  const [hour, minute] = time.split(':').map(Number);
  date.setUTCHours(hour, minute, 0, 0);
  if (date.getTime() <= now) date.setUTCDate(date.getUTCDate() + 1);
  return date.toISOString().replace('.000Z', 'Z');
}

export function intervalExample(seconds, now) {
  if (!Number.isSafeInteger(seconds) || seconds < 1) return '';
  const date = new Date(now + seconds * 1000);
  return Number.isFinite(date.getTime()) ? date.toISOString() : '';
}
