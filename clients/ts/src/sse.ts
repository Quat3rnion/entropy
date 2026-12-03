type Frame = { event: string; data: string };
const MAX_FRAME = 8 * 1024 * 1024;

/** Parse UTF-8 bytes from Fetch. Discard incomplete events at EOF. */
export async function* readEvents(body: ReadableStream<Uint8Array>): AsyncGenerator<Frame> {
  const reader = body.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let line = "", event = "", data: string[] = [], size = 0, afterCR = false;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      const text = decoder.decode(value, { stream: !done });
      for (const ch of text) {
        const skip = afterCR && ch === "\n";
        afterCR = ch === "\r";
        if (skip) continue;
        if (ch !== "\n" && ch !== "\r") {
          line += ch;
          if (line.length > MAX_FRAME) throw new Error("Chat line too large");
          continue;
        }
        if (!line) {
          if (data.length) yield { event: event || "message", data: data.join("\n") };
          event = ""; data = []; size = 0;
        } else {
          const colon = line.indexOf(":");
          const field = colon >= 0 ? line.slice(0, colon) : line;
          let value = colon >= 0 ? line.slice(colon + 1) : "";
          if (value.startsWith(" ")) value = value.slice(1);
          if (field === "event") event = value;
          else if (field === "data") {
            size += value.length + 1;
            if (size > MAX_FRAME) throw new Error("Chat event too large");
            data.push(value);
          }
        }
        line = "";
      }
      if (done) return;
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
