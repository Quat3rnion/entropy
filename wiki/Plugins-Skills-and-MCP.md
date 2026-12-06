# Plugins, Skills, and MCP

Entropy has three extension types. Do not treat them as interchangeable.

1. Add a skill when you need trusted written guidance. A skill is a `SKILL.md` document and does not run code. Expected result: the skill stays inactive until an operator trusts and enables it.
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
