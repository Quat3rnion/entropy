# Concepts: Tool Call Policy

Tool call policy has two separate checks. First, the run context decides which tools are visible. Then the controller decides whether each call can run.

1. The controller builds a run context for the current phase. It includes the agent, project, profile, and inherited limits. Expected result: the run sees only tools permitted for that context.
2. The agent requests a tool call. The policy evaluates the tool and its resolved arguments. Expected result: the decision is allow, ask, or deny.
3. If the decision is ask, the controller shows the request to an operator. After approval, it checks the call again. Expected result: approval applies only to the reviewed call and scope.
4. If the call is allowed, the execution environment applies its own limits. Expected result: policy permission does not remove sandbox or project restrictions.

A tool name in a list is not permission to use it. An approval does not override a current denial. A child run can add restrictions, but it cannot remove limits from its parent.

An agent sends a request to create, edit, or delete an agent alone in one model turn. The operator approves only that exact proposal. Chat normally waits up to 10 minutes. If nobody decides before the wait ends, the agent must call the tool again to create a new approval request.

General chat shows the agent edit and delete tools to the orchestrator by default, because the orchestrator runs under the default allow-all policy. Specialist profiles and card runs still need an explicit allow rule for those tools.

Use narrow rules for tools that can change files, run commands, access network services, or change board state. Review a saved permission after you change project policy. The controller owns the final decision.

See [Agent and model settings](https://github.com/Quat3rnion/entropy/blob/main/docs/agents-and-models.md#tool-permissions) and [ADR 0002](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0002-one-tool-call-policy.md) for rule matching and approval details.
