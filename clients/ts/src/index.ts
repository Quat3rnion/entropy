// Generated contract types live in the ignored dist directory; `generate`
// rebuilds them from the controller's OpenAPI contract on every build.
import type { components, paths } from "../dist/generated.js";
import { readEvents } from "./sse.js";
export type { components, paths } from "../dist/generated.js";

type Schemas = components["schemas"];
export type ChatEvent =
  | { event: "thinking" | "delta" | "error"; data: string }
  | { event: "tool_call"; data: Schemas["ToolCall"] }
  | { event: "tool_result"; data: Schemas["ToolResult"] }
  | { event: "approval"; data: Schemas["Approval"] }
  | { event: "interaction"; data: Schemas["InteractionRequest"] }
  | { event: "plan"; data: Schemas["PlanEntry"][] }
  | { event: "done"; data: Schemas["ChatResponse"] }
  | { event: "other"; name: string; data: unknown };

type Method = "get" | "post" | "put" | "patch" | "delete";
type Path = keyof paths;
type Methods<P extends Path> = {
  [M in Method]: paths[P][M] extends undefined ? never : M;
}[Method];
type Query<O> = O extends { parameters: { query?: infer Q } } ? Q : never;
type Params<O> = O extends { parameters: { path: infer Q } } ? { path: Q } : { path?: never };
type Body<O> = O extends { requestBody?: { content: { "application/json": infer B } } } ? B : never;
type Input<O> = Params<O> & { query?: Query<O>; signal?: AbortSignal } &
  (O extends { requestBody: { content: { "application/json": unknown } } }
    ? { body: Body<O> } : { body?: Body<O> });
type Inputs<O> = {} extends Input<O> ? [Input<O>?] : [Input<O>];
type Result<O> = O extends { responses: infer R } ? {
  [S in keyof R]: `${S & (string | number)}` extends `2${string}`
    ? R[S] extends { content: { "application/json": infer D } } ? D : never
    : never;
}[keyof R] : never;

export class HttpError extends Error {
  constructor(readonly status: number) { super(`Controller returned HTTP ${status}`); }
}

export interface ClientOptions {
  url: string;
  token?: string;
  /** Use browser-managed session cookies. Fetch defaults to same-origin. */
  credentials?: RequestCredentials;
  fetch?: typeof fetch;
}

export class Client {
  readonly #url: string;
  readonly #fetch: typeof fetch;
  readonly #token?: string;
  readonly #credentials: RequestCredentials;

  constructor(options: ClientOptions) {
    const url = new URL(options.url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.hash || url.search) {
      throw new TypeError("Invalid controller URL");
    }
    this.#url = url.href.replace(/\/+$/, "");
    this.#fetch = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.#token = options.token;
    this.#credentials = options.credentials ?? "same-origin";
  }

  async #request(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
    const headers = new Headers();
    if (this.#token) headers.set("Authorization", `Bearer ${this.#token}`);
    if (body !== undefined) headers.set("Content-Type", "application/json");
    const response = await this.#fetch(this.#url + path, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      signal, credentials: this.#credentials, redirect: "error",
    });
    if (!response.ok) throw new HttpError(response.status);
    return response;
  }

  /** JSON operations from the generated contract. Use chat() for streamed turns. */
  async json<P extends Path, M extends Methods<P>>(
    method: M, template: P,
    ...args: Inputs<paths[P][M]>
  ): Promise<Result<paths[P][M]>> {
    // Keep the public generated signature, but erase its path union when
    // building a request; the encoder treats all route values alike.
    const options = (args as unknown[])[0] as {
      path?: Record<string, string>; query?: Record<string, unknown>; body?: unknown; signal?: AbortSignal;
    } | undefined;
    const path = template.replace(/\{([^}]+)\}/g, (_, key: string) => {
      const value = options?.path?.[key];
      if (!value || value === "." || value === ".." || /[\\/]/.test(value)) throw new TypeError("Invalid path parameter");
      return encodeURIComponent(value);
    });
    const query = Object.entries(options?.query ?? {}).filter(([, value]) => value !== undefined)
      .map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`).join("&");
    const response = await this.#request(method.toUpperCase(), query ? `${path}?${query}` : path, options?.body, options?.signal);
    return response.json() as Promise<Result<paths[P][M]>>;
  }

  projects(signal?: AbortSignal) {
    return this.json<"/api/projects", "get">("get", "/api/projects", { signal });
  }

  cards(project: string, signal?: AbortSignal) {
    return this.json<"/api/projects/{project}/cards", "get">("get", "/api/projects/{project}/cards", { path: { project }, signal });
  }

  sessions(signal?: AbortSignal) {
    return this.json<"/api/sessions", "get">("get", "/api/sessions", { signal });
  }

  async *chat(input: Schemas["ChatRequest"], signal?: AbortSignal): AsyncGenerator<ChatEvent> {
    const response = await this.#request("POST", "/api/chat/stream", input, signal);
    if (response.headers.get("Content-Type")?.split(";")[0].trim().toLowerCase() !== "text/event-stream" || !response.body) {
      throw new Error("Expected text/event-stream");
    }
    for await (const frame of readEvents(response.body)) {
      // Controller events always carry JSON. An unrecognized event is still available to callers.
      const data: unknown = JSON.parse(frame.data);
      switch (frame.event) {
        case "thinking": case "delta": case "error":
          if (typeof data !== "string") throw new Error("Invalid chat text");
          yield { event: frame.event, data };
          if (frame.event === "error") return;
          break;
        case "done":
          yield { event: "done", data: data as Schemas["ChatResponse"] };
          return;
        case "tool_call":
          yield { event: "tool_call", data: data as Schemas["ToolCall"] };
          break;
        case "tool_result":
          yield { event: "tool_result", data: data as Schemas["ToolResult"] };
          break;
        case "approval":
          yield { event: "approval", data: data as Schemas["Approval"] };
          break;
        case "interaction":
          yield { event: "interaction", data: data as Schemas["InteractionRequest"] };
          break;
        case "plan":
          yield { event: "plan", data: data as Schemas["PlanEntry"][] };
          break;
        default:
          yield { event: "other", name: frame.event, data };
      }
    }
    throw new Error("Chat closed before a terminal event");
  }
}
