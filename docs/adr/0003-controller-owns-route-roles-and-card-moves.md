# The controller owns route roles and card moves

The route catalogue defines each HTTP operation with its method, path
template, required role, handler, and request and response shapes.
The controller uses the same catalogue to dispatch requests, check roles,
generate OpenAPI, and tell the panel which operations its session can use.
The panel takes the first matching route hint, in the same order as the
controller. Literal paths come before templates that also match them.

An unregistered method and path do not dispatch. With sign-in on, a caller
with a valid session now receives 404 instead of a role-based 403 for an
unknown path. Native Android launch controls use a separate credential,
so OpenAPI and the panel route hints omit them.

The board sends `allowed_moves` and `allowed_actions` with each card instead
of asking the panel to keep its own transition rules. These fields report
phase-level options. The controller still validates each action when it
receives the request. For example, a dependency or a publication in
progress can prevent an otherwise valid move.
