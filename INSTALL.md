# Install Entropy v0.5.3

Use Linux x86-64 for the container, AppImage, Flatpak, or tarball. The
GitHub tarball requires glibc 2.39 or later. The AppImage includes its own
Linux loader and glibc from v0.4.2; the v0.4.1 AppImage requires glibc 2.39.
Use Android 7.0 or later on ARM64 or x86-64 for the APK. Use Windows
x86-64 for the desktop installer. It needs the Microsoft Edge WebView2
Evergreen runtime. Use GitHub CLI (`gh`) to get
release files. If the repository is private, the operator must give you
access and you must sign in with `gh auth login`.

## Release provenance

The canonical signed downloads are the files of the GitHub release
`Quat3rnion/entropy`. Their `SHA256SUMS` are signed with minisign and the
release files carry build attestations. The procedures in this document
download from GitHub.

The GitLab project packages the same tags independently. Its packages
use the same file names but contain different bytes. They are not
signed with minisign and are not attested. Do not check a GitLab
package against a GitHub `SHA256SUMS`, and do not reuse a GitHub hash
for a GitLab package. If you install a GitLab package, compute its
checksum from the downloaded file. The Windows installer is published
only in the GitHub release.

## Verify the release tag

For a public release, use Git 2.34 or later and OpenSSH 8.8 or later.
Clone the default branch. Do not check out the tag.

```sh
git clone --branch main https://github.com/Quat3rnion/entropy.git entropy-tag-check
```

Compare the key line in `entropy-tag-check/.github/allowed_signers` with
[the SSH signing key](SECURITY.md#ssh-tag-key). Stop if they do not match.

```sh
export TAG=v0.5.3
git -C entropy-tag-check -c gpg.ssh.allowedSignersFile=.github/allowed_signers \
  verify-tag "refs/tags/$TAG"
```

Expected: Git reports a good SSH signature for `quaternion@lumina.software`.
Stop if verification fails. For an authorized private rehearsal only,
record the tag signature status in the release notes. The tag can be unsigned.

## Verify a release file

Do these steps for the AppImage, Flatpak, tarball, APK, and Windows
installer. For the container, use the separate Cosign steps. Check the tag first.

1. Get the minisign **public** key. It is `minisign.pub` at the root of the
   repository. Its key ID is `B9355460B493E6AF`. The key line is:

   ```text
   RWSv5pO0YFQ1uT0PwuXWmrC7kaLy3kFClOpw6bHsWE1F4GQbRWaX6pLh
   ```

   Save the file as `$HOME/entropy-release.pub`. Compare the key line with
   the copy in `SECURITY.md`. If they are not the same, stop.
   Install `minisign` and `sha256sum`. Use a new download directory for each
   release. Set `ASSET` to the exact name from the procedure you select.

   ```sh
   export TAG=v0.5.3
   export REPO=Quat3rnion/entropy
   mkdir -p "$HOME/entropy-downloads/$TAG"
   cd "$HOME/entropy-downloads/$TAG"
   ```

   Expected: the shell is in the download directory.

2. In that directory, download and check the file. Stop if a command fails.

   ```sh
   asset_dir="$PWD/$ASSET-files"
   mkdir "$asset_dir" && cd "$asset_dir" &&
     gh release download "$TAG" --repo "$REPO" \
       --pattern "$ASSET" --pattern SHA256SUMS --pattern SHA256SUMS.minisig &&
     minisign -Vm SHA256SUMS -p "$HOME/entropy-release.pub" &&
     (awk -v name="$ASSET" '$2 == name' SHA256SUMS | sha256sum -c -)
   ```

   Expected: minisign reports `Signature and comment signature verified`.
   The checksum check reports `<asset name>: OK`. Use this directory for
   the install step. Move it aside before you repeat a download.

3. For a public release, verify the build provenance with GitHub CLI.
   Sign in with `gh auth login` if GitHub CLI asks you to sign in.

   ```sh
   (
     for file in "$ASSET" SHA256SUMS SHA256SUMS.minisig; do
       gh attestation verify "$file" --repo Quat3rnion/entropy \
         --signer-workflow Quat3rnion/entropy/.github/workflows/release.yml \
         --source-ref "refs/tags/$TAG" || exit 1
     done
   )
   ```

   Expected: all three checks pass. Stop if any check fails. For an
   authorized private rehearsal only, record that there is no build
   provenance for the release files.

## Experiment worker

Each Linux package contains `entropy-experiment-worker`. The Android and
Windows packages do not contain it.

| Package | Worker path | `entropy` CLI in the package |
| --- | --- | --- |
| Container image | `/usr/local/bin/entropy-experiment-worker` | Yes |
| AppImage | `usr/bin/entropy-experiment-worker` in an extracted copy | No |
| Flatpak | `/app/bin/entropy-experiment-worker` in the sandbox | No |
| Tarball | `$PREFIX/bin/entropy-experiment-worker` | Yes |

### Register a worker

You can register a worker only with the CLI. An Owner sends a JSON request
on standard input. Sign in to get the Owner session token and your project ID:

```sh
read -r -p 'Owner name: ' OWNER
read -r -s -p 'Password: ' PASSWORD; echo
export ENTROPY_TOKEN="$(OWNER="$OWNER" PASSWORD="$PASSWORD" \
  jq -n '{name: env.OWNER, password: env.PASSWORD}' |
  curl -fsS -H 'Content-Type: application/json' --data @- \
    "$ENTROPY_URL/api/auth/login" | jq -r .token)"
unset PASSWORD
curl -fsS -H "Authorization: Bearer $ENTROPY_TOKEN" "$ENTROPY_URL/api/projects" |
  jq -r '.[] | "\(.id) \(.name)"'
```

This example registers a local worker from a tarball installation. Make the
worker secret with `openssl rand -hex 16`.

```sh
"$PREFIX/bin/entropy" experiment fleet --dir "$ENTROPY_STATE_DIR" <<JSON
{"op":"register","project":"PROJECT_ID","worker":{"id":"local","kind":"local",
 "binary":"$PREFIX/bin/entropy-experiment-worker","token":"WORKER_SECRET",
 "queue":"none","unconfined_local":true,"verifiers":{"NAME":"SHA256"}}}
JSON
echo '{"op":"list"}' |
  "$PREFIX/bin/entropy" experiment fleet --dir "$ENTROPY_STATE_DIR"
```

Expected: the first command shows the worker record without its secret. The
second command shows a list that contains it.

A local worker runs the verifier and the measured code as the controller
user, outside the sandbox. That code can read the controller state.
`"unconfined_local":true` is the Owner acknowledgement of this risk. The
controller refuses a local worker without it. The `verifiers` field gives the
name and SHA-256 of each verifier program that the worker can run.

For the other worker kinds, send these requests to the same command. `host`
is the ID of a confirmed SSH host profile of the project.

- SSH: `{"op":"register","project":"PROJECT_ID","worker":{"id":"gpu","kind":"ssh","host":"HOST_ID","queue":"none"}}`
- Outbound: `{"op":"register","project":"PROJECT_ID","worker":{"id":"far","kind":"outbound","queue":"none","token":"WORKER_SECRET"}}`

Restart the controller after you register the first outbound worker. Then, on
the worker host, set `ENTROPY_FLEET_TOKEN` to the worker secret and start
`entropy-experiment-worker --transport outbound --endpoint ENDPOINT --worker-id far --queue none`.
The endpoint is `unix:<state-dir>/experiments/fleet/inbound.sock` on the same
host, or `tcp://HOST:PORT` after you set the fleet `inbound_tcp` setting.

### Lease queue

The `queue` field selects how a worker reserves the GPU. No package supplies
a queue program.

- `"none"`: the worker uses no external leases. Use this on a host without a
  `resource-queue` program. Make sure that no other work uses the GPU.
- `"search"`: the worker finds `resource-queue` in `PATH` or `~/.local/bin`.
- An absolute path: the path of `resource-queue` on the worker host.

Without this field, the fleet `queue_bin` setting applies. If both are
absent, registration fails.

### Scratch files and verifiers

| Worker | Scratch directory |
| --- | --- |
| Local | `<state-dir>/experiments/scratch` |
| SSH | `~/.local/state/entropy-fleet` of the SSH user, or the `scratch` field |
| Outbound | The `--root` option, or `~/.local/state/entropy-fleet` |

Put each verifier program in the `verifiers` directory below the scratch
directory of the worker. If a local socket path is too long, the controller
puts the socket in `$XDG_RUNTIME_DIR` or the temporary directory.

### SSH hosts

The controller copies its worker file to the SSH host. The default source
file is `<state-dir>/experiments/fleet/bin/entropy-experiment-worker`. To use
the packaged file, send
`{"op":"configure","settings":{"worker_binary":"/ABSOLUTE/PATH"}}` to the
same CLI command. The SSH host must have the same CPU architecture as that
file and glibc 2.39 or later. It must also have `/bin/sh`, `sha256sum` and
`install`.

### Container image

The image contains the CLI. Run it in the container:

```sh
docker exec -i -e ENTROPY_TOKEN entropy \
  entropy experiment fleet --dir /var/lib/entropy <<'JSON'
{"op":"list"}
JSON
```

For a local worker, set `binary` to
`/usr/local/bin/entropy-experiment-worker`. The scratch files are in the
state volume.

### AppImage

The AppImage does not contain the CLI. Use `entropy` from the tarball of the
same release. Set `--dir` to the state directory of the desktop controller,
`${XDG_DATA_HOME:-$HOME/.local/share}/software.lumina.entropy/controller`.
To sign in, start the AppImage from a terminal and set `ENTROPY_URL` to the
`Bundled controller:` address that it prints, without the final `/`.

The mount path of the AppImage changes at each start. Do not register it. Run
`./"$ASSET" --appimage-extract` in a permanent directory. Register the full
path of `squashfs-root/usr/bin/entropy-experiment-worker` as `binary`. It
uses the libraries in that directory. Extract again after each upgrade. For
an SSH worker, set `worker_binary` to the worker from the tarball, not to the
file in the extracted copy.

### Flatpak

The Flatpak contains the worker but not the CLI. You can register a local
worker without a new permission. Copy `entropy` from the tarball of the same
release into the application data directory, and run it in the sandbox:

```sh
export DATA="$HOME/.var/app/software.lumina.Entropy/data"
cp entropy "$DATA/entropy"
echo '{"op":"list"}' | flatpak run --user --command="$DATA/entropy" \
  software.lumina.Entropy experiment fleet \
  --dir "$DATA/software.lumina.entropy/controller"
```

Use the same command for `register`, with
`/app/bin/entropy-experiment-worker` as `binary`. To sign in, start the
application from a terminal and use its `Bundled controller:` address as
`ENTROPY_URL`. A verifier runs in the sandbox and can use only the programs
and libraries in it. A measurement in the Flatpak is not tested. Use the
tarball or the container image for measurements. An outbound worker in the
sandbox keeps its default scratch files only until it stops. Set `--root` to
a directory below `$DATA`.

## 1. Container image

1. Install Docker, Cosign, and `jq`. If the registry package is private,
   the operator must give you a GitHub token with `read:packages` and
   access to the package. Use `docker login ghcr.io --username YOUR_GITHUB_LOGIN`;
   enter the token at the password prompt. Omit login for a public package.

2. [Verify the release tag](#verify-the-release-tag). For a public release,
   verify the image signature with Cosign. Check the signature status in
   the GitHub release notes.
   If it says `unsigned (private rehearsal)`, do not use that image as a
   verified public artifact. In an authorized private rehearsal only, use
   the exact digest from the notes and record that it was not signed:

   ```sh
   export TAG=v0.5.3
   notes="$(gh release view "$TAG" --repo Quat3rnion/entropy --json body --jq .body)" &&
     grep -Fxq 'Container image signature: unsigned (private rehearsal).' <<< "$notes" &&
     ref="$(sed -n 's/^Container image digest: \([^ ]*\)[.]$/\1/p' <<< "$notes")" &&
     [[ "$ref" =~ ^ghcr\.io/quat3rnion/entropy@sha256:[0-9a-f]{64}$ ]] &&
     export ENTROPY_IMAGE="$ref"
   ```

   Expected: `ENTROPY_IMAGE` contains the rehearsal digest. This checks
   the format and status, not the signature. Continue to step 3.

   For a signed image, use the digest that Cosign verifies to start the
   controller.

   ```sh
   export TAG=v0.5.3
   image=ghcr.io/quat3rnion/entropy
   cosign verify \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     --certificate-identity "https://github.com/Quat3rnion/entropy/.github/workflows/release.yml@refs/tags/$TAG" \
     "$image:$TAG" > entropy-cosign.json &&
     digest="$(jq -er '.[0].critical.image["docker-manifest-digest"]' entropy-cosign.json)" &&
     export ENTROPY_IMAGE="$image@$digest"
   ```

   Expected: Cosign verifies the certificate and signature.
   `ENTROPY_IMAGE` contains the signed `sha256:` digest.

   Verify the build provenance for that same digest:

   ```sh
   gh attestation verify "oci://$ENTROPY_IMAGE" --repo Quat3rnion/entropy \
     --signer-workflow Quat3rnion/entropy/.github/workflows/release.yml \
     --source-ref "refs/tags/$TAG"
   ```

   Expected: GitHub CLI verifies the attestation for the image digest.
   Stop if verification fails.

3. Start the image with a persistent named volume for controller state. The
   internal HTTP port is `8080`. Publish it on loopback only.

   ```sh
   docker volume create entropy-state
   docker run -d --name entropy --restart unless-stopped \
     -p 127.0.0.1:8080:8080 -v entropy-state:/var/lib/entropy \
     "$ENTROPY_IMAGE"
   export ENTROPY_URL=http://127.0.0.1:8080
   ```

   Expected: Docker prints the volume name and the container ID. The named
   volume holds controller state only; it is not a project checkout. If the
   controller must work on a host checkout, bind-mount that checkout and set
   `ENTROPY_FS_ROOTS`. The Projects page **New** action creates the project
   folder inside a root that you choose. That root must be writable by the
   container user. If the root check reports a reason, check the host folder
   owner, the container UID and GID, and the mount flags before you change
   permissions. See
   [bind-mounted state and project checkouts](docs/install.md#bind-mounted-state-and-project-checkouts).
   Do [the health and sign-in checks](#health-and-first-sign-in). Use
   [the sandbox guide](docs/install.md#permit-worker-sandboxes) before
   you start agent runs. A healthy container can still refuse a worker run.

4. Back up the default SQLite volume. Stop the container first.
   Do not overwrite an existing backup. Keep the archive private.

   ```sh
   docker stop entropy
   (umask 077; set -C; docker run --rm --entrypoint tar \
     -v entropy-state:/var/lib/entropy:ro "$ENTROPY_IMAGE" \
     -C /var/lib/entropy -cf - . > entropy-state.tar)
   tar -tf entropy-state.tar
   docker start entropy
   ```

   Expected: the archive lists the state files, then Docker starts `entropy`.
   For a restore, keep that container stopped. Restore to a volume that
   does not already exist. The operator must check and reconcile pending
   work before dispatch resumes.

   ```sh
   docker stop entropy
   ! docker volume inspect entropy-restored >/dev/null 2>&1 &&
     docker volume create entropy-restored &&
     docker run --rm -i --entrypoint tar -v entropy-restored:/var/lib/entropy \
       "$ENTROPY_IMAGE" -C /var/lib/entropy -xf - < entropy-state.tar
   ```

   Expected: the extraction exits with status `0`. Use `entropy-restored`
   in the mount command in step 3 and use a new container name. Keep the
   previous volume until you verify the recovered state.

5. To upgrade, back up the volume. Repeat step 2 with the new tag. Run
   `docker rm -f entropy`, then repeat step 3 with the same volume.
   To uninstall, run `docker rm -f entropy` without starting a new
   container. Expected: Docker prints `entropy` and retains the data
   volume. Delete that volume only if the operator approves data loss.

## 2. AppImage

The v0.4.2 build is the first build that includes the Linux loader and
glibc for the desktop, the controller and the WebKit processes. The
application still uses the host kernel, graphical session and system
services.

1. Install Git and Bubblewrap if you need local agent runs. In a graphical
   Linux session, verify the asset. For v0.4.1 and earlier, use
   `entropy-linux-x86_64.AppImage` instead.

   ```sh
   export ASSET=entropy-x86_64.AppImage
   ```

   Expected: this selects the AppImage in [the verification procedure](#verify-a-release-file).

2. Use the verified file. The extract-and-run option does not need FUSE.

   ```sh
   chmod +x "$ASSET"
   APPIMAGE_EXTRACT_AND_RUN=1 "./$ASSET"
   ```

   Expected: first start opens **Set up Entropy**. The operator must select
   **Use this computer** or enter a trusted controller URL and select
   **Connect**. Local mode prints `Bundled controller: http://127.0.0.1:PORT/`;
   use that address for [the health and sign-in checks](#health-and-first-sign-in).
   Remote mode uses the remote controller's URL and state.

3. Close the window to stop the local controller. For local backup and
   restore, use [the desktop state procedure](#desktop-state) with
   this path:

   ```sh
   export ENTROPY_STATE_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/software.lumina.entropy/controller"
   ```

   Expected: this points to the local controller state after its first start.
   To upgrade, back up the state and launch a newly verified AppImage.
   To uninstall, close the application and remove only the AppImage:

   ```sh
   rm -- "$ASSET"
   ```

   Expected: the AppImage file is gone. The local state and configuration remain.

## 3. Flatpak bundle

1. Install Flatpak. The operator must approve adding Flathub as a source
   for the runtime. Verify the asset before you install it:

   ```sh
   export ASSET=entropy-linux-x86_64.flatpak
   ```

   Expected: this selects the Flatpak in [the verification procedure](#verify-a-release-file).

2. Install the runtime and bundle, then start the app.

   ```sh
   flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
   flatpak install --user -y flathub org.gnome.Platform//50
   flatpak install --user -y ./entropy-linux-x86_64.flatpak
   flatpak run --user software.lumina.Entropy
   ```

   Expected: Flatpak installs `software.lumina.Entropy` and opens
   **Set up Entropy** on first start. Select **Use this computer** for the
   local panel, or enter a trusted controller URL and select **Connect**.
   Use a remote controller for agent runs. Flatpak local mode cannot
   start a worker sandbox. Local mode prints the ephemeral loopback URL.
   Use it, or the remote URL, for [the health and sign-in checks](#health-and-first-sign-in).

3. Close the window. For a local backup or restore, use
   [the desktop state procedure](#desktop-state) with this path:

   ```sh
   export ENTROPY_STATE_DIR="$HOME/.var/app/software.lumina.Entropy/data/software.lumina.entropy/controller"
   ```

   Expected: this points to the local controller state after its first start.
   To upgrade, back up the state, verify the new bundle, then run:

   ```sh
   flatpak install --user --or-update -y ./entropy-linux-x86_64.flatpak
   ```

   Expected: Flatpak installs the new revision. To uninstall, run:

   ```sh
   flatpak uninstall --user -y software.lumina.Entropy
   ```

   Expected: Flatpak removes the application and retains its data.

## 4. Linux tarball

1. Use Bash, Git, `tar`, `curl`, and `jq`. Install Bubblewrap and enable
   user namespaces for worker sandboxes. Install `sqlite3`, `ss`, and
   Python 3.9 or later for backup and restore. Verify the asset:

   ```sh
   export ASSET=entropy-linux-x86_64.tar.gz
   ```

   Expected: this selects the tarball in [the verification procedure](#verify-a-release-file).

2. Use the verified file. The following commands install for the current
   user. They do not write a systemd service. If you need a system service,
   ask the operator and follow [the host install guide](docs/install.md).

   ```sh
   tar -xzf entropy-linux-x86_64.tar.gz
   cd entropy-linux-x86_64
   export PREFIX="${PREFIX:-$HOME/.local/opt/entropy}"
   export ENTROPY_STATE_DIR="${ENTROPY_STATE_DIR:-$HOME/.local/share/entropy}"
   export ENTROPY_LOG_DIR="${ENTROPY_LOG_DIR:-$HOME/.local/state/entropy}"
   export ENTROPY_LISTEN="${ENTROPY_LISTEN:-127.0.0.1:8080}"
   export ENTROPY_CAPACITY="${ENTROPY_CAPACITY:-2}"
   export ENTROPY_WEB_DIR="$PREFIX/web"
   export ENTROPY_REQUIRE_AUTH=1
   umask 077
   ENTROPY_SKIP_SYSTEM=1 bash scripts/install.sh
   "$PREFIX/bin/entropy" version
   ```

   The tarball contains `entropy`, `entropy-server`,
   `entropy-experiment-worker`, the web panel and the scripts.

   Expected: the installer says `install complete` and the CLI prints
   `entropy 0.5.3`. Keep the extracted directory for the backup scripts.

3. Start the service in the foreground. Use a different free loopback port
   in `ENTROPY_LISTEN` if `8080` is in use.

   ```sh
   "$PREFIX/bin/entropy-server"
   ```

   Expected: the server prints `entropy controller listening on` with
   the configured address. In a second terminal, set
   `ENTROPY_URL=http://127.0.0.1:8080` (or use the address you set).
   Do [the health and sign-in checks](#health-and-first-sign-in).

4. Wait for `sandbox_warmup` to change from `preparing` before you
   stop the server. Stop it with Ctrl+C. In the first terminal, back
   up the state from the extracted release directory:

   ```sh
   export BACKUP_DIR="${BACKUP_DIR:-$HOME/entropy-backups}"
   bash scripts/backup.sh "$BACKUP_DIR"
   cat "$BACKUP_DIR/latest"
   ```

   Expected: `latest` names a backup directory with `MANIFEST.json`.
   If you use SurrealDB, use [the storage-specific backup procedure](docs/install.md#back-up-the-state)
   instead of these scripts.

5. To restore SQLite, stop the service. Use a new, empty state directory
   and a separate log directory. Keep the original directories.

   ```sh
   export ENTROPY_STATE_DIR="${ENTROPY_STATE_DIR}-restored"
   export ENTROPY_LOG_DIR="${ENTROPY_LOG_DIR}-restored"
   bash scripts/restore.sh "$BACKUP_DIR/latest"
   ```

   Expected: the script prints `restore complete`. Follow the
   [recovery checklist](docs/evidence/M8.2-reconcile.md) before you resume
   dispatch. Use step 3 to start with the restored state.

6. To upgrade, stop the server, make a backup, and run steps 1 to 3 with
   the new tarball and the same prefix and state directory. To uninstall
   a user install, stop the server and remove only the files from the
   dedicated prefix:

   ```sh
   rm -f -- "$PREFIX/bin/entropy" "$PREFIX/bin/entropy-server" \
     "$PREFIX/bin/entropy-experiment-worker" "$PREFIX/VERSION"
   rm -r -- "$PREFIX/web"
   ```

   Expected: the binaries and panel files at the prefix are gone.
   The state directory and backups remain.

## 5. Android APK

1. Install Android platform tools and Build Tools 36.0.0 on the computer.
   The operator must authorize USB debugging on the Android device.
   Verify the asset:

   ```sh
   export ASSET=entropy-android.apk
   ```

   Expected: this selects the APK in [the verification procedure](#verify-a-release-file).

2. Check the APK signature.
   Set `ANDROID_HOME` to the Android SDK path before you run this command.

   ```sh
   "$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --print-certs entropy-android.apk
   ```

   Expected: the verifier prints the signing certificate. Compare its
   SHA-256 digest with the fingerprint in the [GitHub release notes](https://github.com/Quat3rnion/entropy/releases/tag/v0.5.3).
   Stop if the signature is not valid or the fingerprints do not agree.
   Then install the app on the one connected device.

   ```sh
   "$ANDROID_HOME/platform-tools/adb" devices
   "$ANDROID_HOME/platform-tools/adb" install -r entropy-android.apk
   "$ANDROID_HOME/platform-tools/adb" shell am start -W -n software.lumina.entropy/.MainActivity
   ```

   Expected: `adb devices` lists one authorized `device`. The install
   prints `Success`, and the start prints `Status: ok`. Select **Run on this phone** or
   **Connect to a controller**. For remote mode, the operator supplies
   a trusted HTTPS URL. Follow [the sign-in and provider procedure](#health-and-first-sign-in).

3. Local mode uses a private loopback port and a launch credential. An
   external `curl` cannot check that listener. Use the panel to check it
   opens without a controller error. Android local mode uses only SQLite
   and a remote model provider; it cannot use local shell or check tools.
   See [Android operation](docs/install.md#use-entropy-on-android).
   The release also includes `entropy-android-git-source.tar.gz`, which
   contains the corresponding source for the bundled Git executables.
   Verify it under [Verify a release file](#verify-a-release-file) before
   you extract it.

4. To upgrade, verify the new APK and repeat step 2. Android requires the
   same signing key for an in-place upgrade. Stop if the install fails.
   This release has no local Android state backup or restore command.
   Export needed patches from review before uninstall; these are not
   full backups. In remote mode, back up or restore on the server.

5. Uninstall only when the operator approves deletion of the app's
   private data. Run:

   ```sh
   "$ANDROID_HOME/platform-tools/adb" uninstall software.lumina.entropy
   ```

   Expected: `Success`. The app and its local state are gone. Data on a remote
   controller remains.

## 6. Windows desktop

1. Install the Microsoft Edge WebView2 Evergreen runtime if the computer
   does not have it. The installer checks the registry for the runtime. It
   stops with a message and installs nothing when the runtime is missing.
   It never replaces an existing runtime. The executables are not signed.
   Verify the asset:

   ```sh
   export ASSET=entropy-windows-x86_64-setup.exe
   ```

   Expected: this selects the installer in [the verification
   procedure](#verify-a-release-file). Windows can show an unsigned-app
   warning. The minisign check and the attestation still verify the file.

2. Run the installer. It installs for the current user under
   `%LOCALAPPDATA%\Programs\Entropy`. It never needs elevation. Start
   Entropy from the Start menu.

   Expected: first start opens **Set up Entropy**. The operator must select
   **Use this computer** or enter a trusted controller URL and select
   **Connect**. Local mode prints `Bundled controller: http://127.0.0.1:PORT/`;
   use that address for [the health and sign-in
   checks](#health-and-first-sign-in).

3. Worker runs use native PowerShell inside a per-launch AppContainer.
   A project can choose WSL2 worker execution instead; that option needs a
   WSL distro with bubblewrap. Verify the browser tool with a Chromium-based
   browser. A native check passed with Chrome for Testing 159. Edge
   CDP support is not verified.

   Expected: the panel opens and a test worker run completes. Do not treat
   the AppContainer, WSL2, or browser paths as verified on your machine
   until you run the checks.

4. On Windows, `secret.key`, forge credentials, and SSH keys use DPAPI.
   The blobs bind to the current Windows user account. Another account
   cannot open them, and they do not work outside the user profile. Back up
   the state directory and keep it on the same account.

5. To upgrade, back up the state, run the new verified installer, and start
   the app again. To uninstall, run **Uninstall Entropy** from the Start
   menu. The app must be closed first: the uninstall stops with a message
   while an app window is open, and it reports failure when an installed
   file survives. Uninstall removes the installed files and shortcuts.
   The saved controller choice and the controller data directory remain.

## Health and first sign-in

1. For a controller URL you can reach, run the health check. Set
   `ENTROPY_URL` to the URL from the install step, without a final `/`.

   ```sh
   curl --fail --silent --show-error "$ENTROPY_URL/api/health" |
     jq -e 'select(.status == "ok" and (.storage.backend | type == "string") and
       (.storage.durability | type == "string") and (.sandbox_warmup | type == "string"))'
   ```

   Expected: HTTP 200 and JSON with `status: "ok"`, `sandbox_warmup`,
   `storage.backend`, and `storage.durability`. The default backend is
   `sqlite`. `sandbox_warmup` is `preparing`, `ready`, `failed`, or
   `not_required`. Do not treat a healthy listener as proof that worker
   isolation is available. Phone local mode also reports
   `platform: "android_local"` to its launcher.

2. Finish the first-owner setup before you make the controller reachable.
   Until an owner exists, the first caller can create it.
   Open the web panel or use the open application. On a new controller,
   the operator must select a name and password and create the first owner.
   The password needs at least 12 characters.
   If the panel opens with sign-in off, use **Control Center > Access**
   to create the owner, then select **Turn sign-in on** and confirm.
   If the controller already has an owner, sign in with an existing
   account. Expected: the header shows your signed-in name. Do not expose
   a fresh controller on a shared network before this step.

3. Open **Control Center > Providers > Add provider**. The operator must
   select the provider type, endpoint, model, and credential source.
   Prefer a protected host file or environment variable where possible.
   Save it and run **Test**. Expected: a successful provider test shows
   the models that the provider reports. In **Control Center > Agents**,
   select the provider and model for the appropriate route. Use a local
   inference route for offline projects. See [Provider settings](docs/providers.md).

## Desktop state

1. Close the application. Set `ENTROPY_STATE_DIR` as shown in its install
   procedure. Set the backup path to a private directory that does not exist.

   ```sh
   export DESKTOP_BACKUP="$HOME/entropy-desktop-backup"
   test -d "$ENTROPY_STATE_DIR" &&
     (umask 077; mkdir "$DESKTOP_BACKUP") &&
     cp -a -- "$ENTROPY_STATE_DIR/." "$DESKTOP_BACKUP/"
   ```

   Expected: the backup directory contains the stopped controller's state.
   This includes the key file if the controller made one.

2. Restore only with the application closed and after the operator approves
   replacement of the current state. Keep the old state. The `-T` option
   prevents an unintended move into an existing directory.

   ```sh
   test ! -e "$ENTROPY_STATE_DIR.before-restore" &&
     mv -T -- "$ENTROPY_STATE_DIR" "$ENTROPY_STATE_DIR.before-restore" &&
     cp -a -- "$DESKTOP_BACKUP" "$ENTROPY_STATE_DIR"
   ```

   Expected: the backup is now at the controller state path and the
   earlier state is beside it. Use the
   [recovery checklist](docs/evidence/M8.2-reconcile.md) before dispatch.

## Environment reference

- `ENTROPY_STATE_DIR` defaults to `/var/lib/entropy`. The service user must
  be able to write to it. The image uses UID/GID `10001`. Desktop and phone
  launchers set their own paths. The controller keeps worktrees and other
  scratch files in `scratch/` and cloned projects in `projects/`, both
  below this directory.
- `TMPDIR` replaces the `scratch/` directory. If you set it, use a private
  directory that the system does not clean: it can hold work that is not
  committed. The controller does not start if it cannot write to the
  scratch directory, or if `TMPDIR` is another directory in the state
  directory. Cloned projects do not use `TMPDIR`.
- `ENTROPY_LISTEN` defaults to `127.0.0.1:8080`. The image listens on
  `0.0.0.0:8080` inside the container. Desktop and phone local launchers
  use `127.0.0.1:0`; the OS selects the port.
- `ENTROPY_CAPACITY` defaults to `2`. It sets the number of worker slots.
- `ENTROPY_WEB_DIR` enables same-port panel files. If unset, only the API
  is served. Then the Android and desktop apps cannot connect to this port,
  and the controller does not advertise itself with mDNS unless
  `ENTROPY_MDNS=1`. The image sets `/opt/entropy/web`; local launchers set
  their bundled panel path.
- `ENTROPY_REQUIRE_AUTH=1` forces sign-in. The image sets it. On a standalone
  controller, sign-in is off by default unless it was enabled in state.
  Turn sign-in on before you use a reverse proxy. The proxy should pass the
  `Host` header (nginx: `proxy_set_header Host $http_host;`). Use a trusted
  HTTPS reverse proxy for remote access.
- While sign-in is off, the controller listens only on a loopback address.
  `ENTROPY_ALLOW_OPEN_LISTEN=1` allows another address. Then every client
  that reaches the address controls the controller.
- `ENTROPY_SECRET_KEY` is optional. It must encode 32 bytes in hex or
  Base64. If unset, the controller generates `secret.key` in the state
  directory. Back up the key privately; changing it can make credentials
  unreadable.
- Release packages support only SQLite. To use SurrealDB on a Linux
  controller, build from source with `--features harness/surrealdb`.
  This adds SurrealDB under its Business Source License 1.1 terms.
  See [storage setup](docs/install.md#select-the-storage-backend).
  On a source build with this feature, `ENTROPY_STORE_BACKEND` can select
  SQLite or embedded SurrealKV before first start.
  The installer reads `ENTROPY_SURREAL_URL`, `ENTROPY_SURREAL_NAMESPACE`,
  `ENTROPY_SURREAL_DATABASE`, and optionally `ENTROPY_SURREAL_DECLARED_SYNC`.
- `ENTROPY_FS_ROOTS` limits file selection to colon-separated roots. The
  Projects page uses these roots for new project folders and reports a
  reason for every root that the controller cannot use.
  `ENTROPY_BWRAP` and `ENTROPY_CHROMIUM` override executable paths for the
  respective worker tools. Workstation overlays need bubblewrap 0.11 or later
  and kernel support for unprivileged overlays. Without that support, only the
  workstation home is writable outside the checkout and temporary directories.
  `ENTROPY_DISABLE_WORKSTATION_OVERLAY`, when set, also selects home-only mode.
  These settings are not needed to start the panel.
- `ENTROPY_OTLP_ENDPOINT` enables trace export. `ENTROPY_OTLP_TOKEN_ENV`
  names the variable that contains its token. `ENTROPY_MODELS_DEV_URL`
  overrides the pricing URL. `ENTROPY_PUBLIC_URL` sets the base for
  controller links in publication output. `ENTROPY_PLUGIN_JCO` is an
  optional absolute path for JavaScript plugin packaging.
- `ENTROPY_GITLAB_API`, `ENTROPY_GITLAB_WEB`, and `ENTROPY_FORGE_CALL_TIMEOUT_MS`
  set forge connections. The GitLab variables have no default: set both to use
  a token from the controller environment. Use project-scoped credentials.
- `ENTROPY_URL`, `ENTROPY_TOKEN`, and `ENTROPY_SESSION_COOKIE` configure
  CLI connections. Keep the token and cookie private. A token ends after 30
  days without use; then sign in again. `ENTROPY_ACP_PROJECT`,
  `ENTROPY_ACP_PROFILE`, and `ENTROPY_ACP_PROVIDER` select the enrolled
  project, agent profile, and provider for an ACP editor session. `PREFIX`,
  `ENTROPY_USER`, and `ENTROPY_SKIP_SYSTEM` are installer options.
  `ENTROPY_LOG_DIR` and `ENTROPY_BIN` are backup-script options.
- Leave `ENTROPY_LOCAL_APP`, `ENTROPY_ANDROID_TOKEN`, `ENTROPY_ANDROID_GIT`,
  and `ENTROPY_ANDROID_GIT_HOME` to their launchers. The controller sets
  the worker and Git helper variables. Leave test-only variables unset.
