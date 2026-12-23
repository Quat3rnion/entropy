# Plugins, Skills, and MCP

Entropy has three extension types. Do not treat them as interchangeable.

1. Add a skill when you need trusted written guidance. A skill is a `SKILL.md` document and does not run code. Expected result: the skill stays inactive until an operator trusts and enables it. An agent change to an approved skill removes the approval. Read the exact source before you approve a skill; hidden characters show as marks. An agent cannot propose a skill with text that looks like a credential.
2. Add an MCP server when you need an external tool service. Importing it does not connect or call tools. Trust the server, connect it, and classify discovered tools before use. Expected result: agents can call only read-only tools that you explicitly allow.
3. Add a plugin when you need controller-managed hooks, tools, or panels. Review its package and requested capabilities. Expected result: the plugin remains a proposal until an operator approves its revision and grants.
4. Enable only the extension you reviewed. Check its status and receipts after use. Expected result: the controller records which trusted extension ran and what it did.

Plugins run in a sandbox by default. Native process mode needs a separate, higher-trust approval. A plugin's capability grant does not grant trust to a skill or MCP server. MCP servers may run code on the controller host, so review their configuration and environment access.

Treat registry content as third-party input. A preview is not proof that a package is safe. Remove access when an extension is no longer needed.

Use the [Entropy task skills](https://github.com/Quat3rnion/entropy/blob/main/docs/skills-and-mcp.md#entropy-task-skills) to help an agent install, operate, or change Entropy. Read a skill directly in a coding agent, or review and pin it in Entropy's **Skills Hub**. Skills do not grant tool permissions.

For the full safety model, see [Skills, MCP servers and plugins](https://github.com/Quat3rnion/entropy/blob/main/docs/skills-and-mcp.md) and the [Plugin API](https://github.com/Quat3rnion/entropy/blob/main/docs/plugin-api.md).

## Use a local SearXNG instance

1. Approve and enable the bundled **Web search** plugin with the **Offer tools** and **Fetch HTTP** capabilities.
2. In the plugin's **Configuration** JSON editor, set these fields to values the controller can reach:

   ```json
   {
     "provider": "searxng",
     "base_url": "http://127.0.0.1:8080"
   }
   ```

   Use this loopback address only if SearXNG listens on port 8080 on the controller. Keep any other configuration keys you need.
3. Enable JSON output on the SearXNG instance. Add the value `"json"` to `search.formats`. Then run `web_search` to check the connection.

The controller permits this plugin to reach the configured SearXNG host and port. Offline and Local-only still block plugin HTTP calls.

If `managed_shell` cannot connect, check its `sandbox network` line. In the default `none` mode, the shell has its own network namespace. Its `127.0.0.1` is not the controller's loopback interface. The plugin setting and the browser allowlist do not grant network access to the shell. Keep the shell isolated for web searches.

## Connect to Qt Creator

Entropy sends each HTTP JSON-RPC message with POST. It accepts a JSON reply. For a `text/event-stream` reply, it buffers the response and waits for it to close. It parses each `data:` line as one complete JSON value. It returns the first value with a matching JSON-RPC ID. It does not join multiple `data:` lines or split JSON across lines. The blocking client can wait up to 25 seconds for response headers and another 25 seconds for the body. These waits are independent, not one total 25-second deadline. See [Reqwest's blocking client timeout setting](https://docs.rs/reqwest/0.13.5/reqwest/blocking/struct.ClientBuilder.html#method.timeout). Entropy does not open the legacy GET **/sse** stream or follow its endpoint event.

Qt Creator 21 exposes Streamable HTTP at its displayed base address. Use that address without an **/sse** suffix. See the [Qt Creator server registration](https://code.qt.io/cgit/qt-creator/qt-creator.git/tree/src/plugins/mcpserver/mcpserverplugin.cpp?h=21.0) and [MCP server settings](https://doc.qt.io/qtcreator/creator-how-to-mcp-server.html). Qt Creator 19's [server implementation](https://code.qt.io/cgit/qt-creator/qt-creator.git/tree/src/plugins/mcpserver/mcpserver.cpp?h=19.0) uses the legacy GET **/sse** flow. Entropy cannot use it as-is.

If the Qt Creator MCP settings page is absent, activate **Qt Creator MCP Server** at **Preferences > Extensions > Browse**. Restart Qt Creator after activation. See [Activate extensions](https://doc.qt.io/qtcreator/creator-how-to-load-extensions.html).

1. Open **Preferences > AI > Qt Creator MCP Server**. Enable the server. Keep **Listen on** set to **Localhost (127.0.0.1)** when both programs share a network namespace. Set **Port** to a fixed, unused port. Select **Apply** before copying the listen address shown by Qt Creator. **Automatic** selects a free port, but Entropy does not discover or update a changed port. If the port changes, follow the URL-rebinding steps below.
2. In Entropy's **MCP servers** view, choose **Add a MCP server by hand**. Set **Scope** to **Project** unless you intend to expose the record in every project. Manual records default to **User (every project)**. Enter a name and source. Select **Network (url)**. Qt Creator copies a host and port without a scheme. For a loopback server, set the Entropy URL to `http://127.0.0.1:PORT`. Replace PORT with the port shown by Qt Creator. Do not add **/sse**.
3. Review the source and approve the untrusted proposal. Enter a note that explains why you trust the server. Approval does not enable the record. After approval, open **Edit configuration**.
4. Confirm that **url** is `http://127.0.0.1:PORT`, with PORT replaced by the port shown by Qt Creator. If Qt Creator requires a token, set the controller's **AUTHORIZATION** environment variable to `Bearer <token>`. Add **AUTHORIZATION** to **env_names**:

   ```json
   {
     "url": "http://127.0.0.1:PORT",
     "env_names": ["AUTHORIZATION"]
   }
   ```

   Replace PORT with the port shown by Qt Creator. Select **Save configuration** after you edit these values. Entropy maps **AUTHORIZATION** to the **Authorization** header. It reads the value from the controller's environment and does not store it in the record. The editor saves the whole object, so keep other configuration keys you need.

   Every record that lists the exact same environment-variable name receives the same value. On Unix, environment lookup is case-sensitive, but Entropy maps names matching **AUTHORIZATION** to the **Authorization** header case-insensitively. Use the exact name **AUTHORIZATION** in both the controller environment and **env_names**. The value is shared by all records that list that name; it is not stored per record. Do not share it across different server trust boundaries.

   Qt Creator creates a new token when it starts. Update the controller service environment when the token changes.

5. Add **localhost**, **127.0.0.1**, and **::1** to both **NO_PROXY** and **no_proxy** in the controller service environment. Keep any existing entries.

   ```text
   NO_PROXY=localhost,127.0.0.1,::1
   no_proxy=localhost,127.0.0.1,::1
   ```

   Restart the controller after you set or change **AUTHORIZATION**, **NO_PROXY**, or **no_proxy**. Restart it before you probe the MCP server.

   Entropy uses Reqwest and honors inherited **HTTP_PROXY**, **HTTPS_PROXY**, and **ALL_PROXY** settings. An HTTP proxy could receive a bearer token sent to a plain-HTTP loopback address. Use HTTPS for every non-loopback endpoint. Never use plain HTTP for a remote host. See [Reqwest proxy behavior](https://docs.rs/reqwest/0.13.5/reqwest/struct.ClientBuilder.html#method.no_proxy).
6. Select **Connect and test** only after you save the configuration and restart the controller if you changed its environment. The probe reads the saved **url** and **env_names**, not unsaved editor text. It checks the server and lists tools. It does not enable the record or permit agent tool calls. Enable the record separately after you review the endpoint and tools. Mark each tool **Read-only** only after you verify that it cannot change anything. Leave all other tools **Blocked**.

Qt Creator's **fs_read_text** accepts explicit local and remote paths that Qt Creator can access. It reads open documents from the editor buffer, which can contain unsaved changes. It reads other paths from file contents. The separate **editor_get_text** tool reads the current text editor, including unsaved changes. It also works with temporary editors that have no file path. Neither tool is limited to the Entropy workspace. Project scope limits which Entropy project can call the server. It does not limit the paths Qt Creator can access. Review disclosure risks as well as write risks. See the [Qt Creator MCP tool reference](https://doc.qt.io/qtcreator/creator-reference-mcp-server-tools.html) and [Qt Creator 21 tool source](https://code.qt.io/cgit/qt-creator/qt-creator.git/tree/src/plugins/mcpserver/mcpcommands.cpp?h=21.0).

Project **Offline** and **Local-only** policies block agent MCP calls, even if **Connect and test** succeeded.

Before you change **url** on an enabled record, disable the record. If it stays enabled, the next agent call uses the new URL before a new probe. After you save the URL, select **Connect and test**. Verify the server name and tool list. Review every access setting. Re-enable the record only after these checks. When you replace a server, add a new record and retire the old one. A URL change does not clear the record's prior tool grants.

Qt Creator 21 allows up to 64 live sessions. It reclaims sessions idle for more than 30 minutes when another session needs a slot. See the [Qt Creator 21 server source](https://code.qt.io/cgit/qt-creator/qt-creator.git/tree/src/libs/mcp/server/mcpserver.cpp?h=21.0). Entropy creates a new session for every probe and tool call. It does not reuse sessions or send HTTP DELETE. One probe plus 63 rapid tool calls can fill all 64 slots. Further requests can fail until Qt Creator reclaims idle sessions.
