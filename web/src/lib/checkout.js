export function editableText(entry, data) {
  const text = data?.text;
  // A bounded preview may end inside a UTF-8 character. The controller checks the original.
  return entry?.kind === 'file' && typeof text === 'string' && !text.includes('\0')
    && (data.truncated || !text.includes('\uFFFD'));
}

export function inputChunks(text) {
  const bytes = new TextEncoder().encode(text), chunks = [];
  for (let i = 0; i < bytes.length; i += 4096) {
    chunks.push(btoa(String.fromCharCode(...bytes.subarray(i, i + 4096))));
  }
  return chunks;
}

export const outputBytes = data => Uint8Array.from(atob(data), c => c.charCodeAt(0));
