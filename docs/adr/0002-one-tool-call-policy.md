# Every tool call goes through one policy decision

## Context

The agent loop, recipes, commands, and heartbeats assembled their own
permission checks. A new rule could reach one dispatcher but not the others.

## Decision

Use the run context to filter visible tools and decide whether to allow, ask
about, or deny a call. A run context is fixed for one phase. A child keeps
the parent's limits and can add stricter limits. A new phase gets a new
context.

A read-only workspace limits tool calls. It does not specify the answer
format. Card and recipe planning phases also require a structured plan.
Chat in a plan-mode project uses the same read-only policy but can answer
in plain text. The run context sets these properties separately.

The dispatcher presents the question and waits. The policy checks the answer
against the call ID, tool, resolved arguments, and resources. It then makes
a fresh decision before the dispatcher can run the tool. The sandbox still
controls where and how a permitted tool runs.

## Consequences

Dispatchers share the same policy rules and can keep their own feedback and
wait behavior. A visible tool is not an authorization to use it. A saved grant
does not override a current denial.
