// This page is bundled in the desktop shell. No panel script, cookie, or
// controller-supplied HTML enters this window.
const step = document.querySelector("#step");
const projectLabel = document.querySelector("#project");
const error = document.querySelector("#error");
let project;
let previous;
let localDirectory;
let busy = false;

function add(tag, text, parent = step) {
  const node = document.createElement(tag);
  node.textContent = text;
  parent.append(node);
  return node;
}

function page(title) {
  step.replaceChildren();
  error.textContent = "";
  const heading = add("h2", title);
  heading.id = "heading";
  heading.tabIndex = -1;
  heading.focus();
}

function button(title, click) {
  const node = add("button", title);
  node.onclick = click;
  return node;
}

function choose(title, items, label, select) {
  if (!items.length) return add("small", `No ${title} available.`);
  const search = add("input", "", add("label", `Find ${title}`));
  search.type = "search";
  const choices = items.map(item => button(label(item), () => select(item)));
  const empty = add("small", "No matches.");
  empty.hidden = true;
  search.oninput = () => {
    const query = search.value.trim().toLowerCase();
    for (const choice of choices) choice.hidden = !choice.textContent.toLowerCase().includes(query);
    empty.hidden = choices.some(choice => !choice.hidden);
  };
}

async function load(work) {
  if (busy) return;
  busy = true;
  page("Contacting the controller…");
  step.setAttribute("aria-busy", "true");
  try {
    await work();
  } catch (cause) {
    page("SSH setup stopped");
    error.textContent = typeof cause === "string" ? cause : "Unexpected controller response.";
    button("View projects", projects);
  } finally {
    busy = false;
    step.removeAttribute("aria-busy");
  }
}

const request = (action, input = {}) =>
  window.__TAURI_INTERNALS__.invoke("ssh_request", { action, input });

function projects() {
  projectLabel.textContent = "";
  load(async () => {
    const list = await request("projects");
    page("Choose a project");
    choose("projects", list, p => `${p.name} · ${p.id}`, p => {
      project = p.id;
      previous = p.ssh_location ?? null;
      localDirectory = p.directory ?? null;
      projectLabel.textContent = `${p.name} · ${p.id}`;
      profiles();
    });
  });
}

const describe = p => `${p.alias} · ${p.user}@${p.address}:${p.port}`;

function profiles() {
  load(async () => showProfiles(await request("profiles", { project })));
}

function showProfiles(list) {
  page("Project connections");
  button("New connection", () => identities(list.filter(p => p.pin)));
  button("Change project", projects);
  choose("connections", list, describe, p => {
    page(describe(p));
    if (p.pin) {
      add("p", "Pinned host key");
      add("code", p.pin.fingerprint);
      button("Set up checkout", () => workspace(p));
    } else {
      button("Scan host key", () => scan(p));
    }
    button("Back", profiles);
  });
}

function identities(jumps) {
  load(async () => {
    const [keys, agents] = await Promise.all([request("keys"), request("agents")]);
    page("Choose a controller identity");
    button("Generate key on controller", () => load(async () => {
      const key = await request("generate");
      page("Install this public key on the SSH host");
      add("code", key.public_key);
      button("Use generated key", () => route(jumps, { key: key.key_ref }));
      button("Back", profiles);
    }));
    choose("installed keys", keys, key => key, key => route(jumps, { key }));
    choose("agent identities", agents, agent => agent.key_ref, agent => route(jumps, { agent }));
    button("Back", profiles);
  });
}

function route(jumps, identity) {
  page("Route to the SSH host");
  button("Connect directly", () => enroll(identity));
  choose("pinned jumps", jumps, describe, jump => enroll(identity, jump));
  button("Back", profiles);
}

function enroll(identity, jump) {
  page("New connection");
  add("small", `${identity.key ?? identity.agent.key_ref} · ${jump ? describe(jump) : "Direct connection"}`);
  const form = add("form", "");
  form.autocomplete = "off";
  function field(label, options = {}) {
    return Object.assign(add("input", "", add("label", label, form)), { required: true }, options);
  }
  const alias = field("Alias (lowercase letters, digits or interior hyphens)", {
    maxLength: 32, pattern: "[a-z0-9](?:[a-z0-9\\-]{0,30}[a-z0-9])?",
  });
  const address = field("Host name or IP address");
  const user = field("SSH user");
  const port = field("Port", { type: "number", min: 1, max: 65535, value: 22 });
  add("button", "Save connection", form);
  button("Cancel", profiles);
  form.onsubmit = event => {
    event.preventDefault();
    load(async () => {
      const profile = await request("create", {
        project, ...identity, alias: alias.value, address: address.value.trim(),
        user: user.value.trim(), port: port.valueAsNumber, jump: jump?.id,
      });
      page(describe(profile));
      button("Scan host key", () => scan(profile));
      button("Back", profiles);
    });
  };
}

function scan(profile) {
  load(async () => {
    const target = { project, profile: profile.id };
    const scanned = await request("scan", target);
    const fingerprint = scanned.candidate?.fingerprint;
    if (scanned.id !== profile.id || scanned.project_id !== project ||
        !/^SHA256:[A-Za-z0-9+/]{43}$/.test(fingerprint)) throw new Error();
    page(describe(scanned));
    add("p", "Compare this fingerprint with the host administrator over a separate channel.");
    add("code", fingerprint);
    button("Fingerprints match — pin host key", () => load(async () => {
      const pinned = await request("confirm", { ...target, fingerprint });
      if (pinned.id !== profile.id || pinned.project_id !== project ||
          pinned.pin?.fingerprint !== fingerprint) throw new Error();
      page("Host key pinned");
      add("p", "Checkout approval is separate.");
      button("Set up checkout", () => workspace(pinned));
      button("View connections", profiles);
    }));
    button("Cancel", profiles);
  });
}

function workspace(profile) {
  page(describe(profile));
  add("code", profile.pin.fingerprint);
  add("p", "Install or update the verified Entropy helper under this SSH account. This does not change the checkout.");
  button("Approve helper installation", () => load(async () => {
    await request("provision", { project, profile: profile.id, fingerprint: profile.pin.fingerprint, approved: true });
    page("Helper installed");
    button("Browse remote folders", () => browse(profile, ""));
    button("Back", profiles);
  }));
  button("Browse with installed helper", () => browse(profile, ""));
  button("Cancel", profiles);
}

function browse(profile, path) {
  load(async () => {
    const { directory, folders, checkout } = await request("browse", { project, profile: profile.id, directory: path });
    if (!directory.startsWith("/") || (path && path !== directory)) throw new Error();
    page(describe(profile));
    add("code", directory);
    if (checkout === true) button("Review this checkout", () => review(profile, directory));
    else add("small", "This folder is not a checkout.");
    button("Back to connections", profiles);
    if (path) button("Remote home", () => browse(profile, ""));
    choose("folders", folders.filter(name => name && !name.includes("/") && ![".", "..", ".git"].includes(name)),
      name => name, name => browse(profile, `${directory.replace(/\/$/, "")}/${name}`));
  });
}

function review(profile, directory) {
  const expected = { expected_directory: localDirectory, expected_ssh_location: previous };
  page("Change the project checkout?");
  add("p", `Current local folder: ${localDirectory ?? "None"}`);
  add("p", `Current SSH checkout: ${previous ? `${previous.profile_id} · ${previous.directory}` : "None"}`);
  add("p", `To: ${describe(profile)} · ${directory}`);
  add("p", "The board stays in place. No files are copied. The project must be idle.");
  button("Approve checkout change", () => load(async () => {
    previous = await request("location", { project, profile: profile.id, directory, approved: true, ...expected });
    localDirectory = null;
    page("Checkout changed");
    button("View connections", profiles);
  }));
  button("Cancel", profiles);
}

projects();
