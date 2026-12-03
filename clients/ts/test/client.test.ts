import { expect, test } from "bun:test";
import { Client } from "../src/index";

test("uses the controller URL, bearer token or browser credentials", async () => {
  const client = new Client({ url: "https://controller.test/", token: "test-token",
    fetch: async (url, init) => {
      expect(url).toBe("https://controller.test/api/projects");
      expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer test-token");
      expect(init?.credentials).toBe("same-origin");
      return Response.json([{ id: "alpha", name: "Alpha" }]);
    }});
  expect((await client.projects())[0].name).toBe("Alpha");
});

test("chat yields split UTF-8 and CRLF frames and stops at done", async () => {
  const response = new ReadableStream<Uint8Array>({
    start(controller) {
      const bytes = new TextEncoder().encode(
        ': comment\r\nevent: thinking\r\ndata: "é"\r\n\r\nevent: delta\ndata: "yes"\n\n' +
        'event: done\ndata: {"text":"yes"}\n\n');
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
      controller.close();
    },
  });
  const client = new Client({ url: "https://controller.test", credentials: "include",
    fetch: async (_url, init) => {
      expect(init?.credentials).toBe("include");
      expect(JSON.parse(String(init?.body))).toEqual({ project_id: "alpha", input: "hi" });
      return new Response(response, { headers: { "Content-Type": "text/event-stream" } });
    }});
  const events = [];
  for await (const event of client.chat({ project_id: "alpha", input: "hi" })) events.push(event);
  expect(events).toEqual([
    { event: "thinking", data: "é" },
    { event: "delta", data: "yes" },
    { event: "done", data: { text: "yes" } },
  ]);
});

test("chat reports a premature disconnect rather than a completed turn", async () => {
  const client = new Client({ url: "https://controller.test", fetch: async () =>
    new Response('event: delta\ndata: "partial reply"\n\n',
      { headers: { "Content-Type": "text/event-stream" } }) });
  const stream = client.chat({ project_id: "alpha", input: "hi" });
  expect((await stream.next()).value).toEqual({event: "delta", data: "partial reply"});
  await expect(stream.next()).rejects.toThrow("before a terminal event");
});
