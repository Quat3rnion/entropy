# Entropy

Entropy runs agents for software development and system administration.
The unit of work is a kanban card. The controller records dependencies,
run attempts, tool results and review evidence in SQLite. The web panel
lets an operator dispatch work, monitor sessions, review changes and
configure providers.

## Install and start

On Linux, use Git, Rust/Cargo and Node.js with npm. From the repository root:

```sh
(cd web && npm ci && npm run build)
sudo ./scripts/install.sh
sudo systemctl enable --now entropy
curl --fail http://127.0.0.1:8080/api/health
```

The default install puts the service and CLI in `/opt/entropy/bin`, the
web files in `/opt/entropy/web` and the controller state in `/var/lib/entropy`.
See [Install Entropy](docs/install.md) for a manual start, backup, restore
and rollback.

## Open the web panel

Serve `/opt/entropy/web` with a static web server. Proxy `/api/` on the
same origin to `http://127.0.0.1:8080`. The controller does not serve the
panel files. To preview the panel locally from the checkout:

```sh
cd web
ENTROPY_CONTROLLER=http://127.0.0.1:8080 npm run preview -- --host 127.0.0.1 --port 18091
```

Open `http://127.0.0.1:18091`. Enroll a checkout and configure a provider
in Control Center. Sign-in is off by default. Keep the controller on a
private connection and see [Sign-in and roles](docs/settings.md#sign-in-and-roles)
before you give other users access.

## Use the CLI

```sh
/opt/entropy/bin/entropy --help
/opt/entropy/bin/entropy version
/opt/entropy/bin/entropy sessions --dir /var/lib/entropy
```

Commands with `--dir` use the local state directory. Run them as a user
with access to that directory.

## Documentation

- [Product scope](docs/product-scope.md) and [milestone plan](docs/plan.md)
- [Settings](docs/settings.md), [providers](docs/providers.md) and
  [agents and models](docs/agents-and-models.md)
- [Kanban workflow](docs/kanban-workflow.md), [chat](docs/chat.md) and
  [Git and GitLab](docs/git-and-gitlab.md)
- [HTTP API](docs/api-reference.md) and [plugin API](docs/plugin-api.md)
- [Browser tests](web/test/browser/README.md)

## License

The workspace manifest declares the MIT license.
