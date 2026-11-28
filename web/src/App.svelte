<script>
  import {onMount} from 'svelte';
  import {api, readAll} from './api.js';
  import Inspector from './Inspector.svelte';
  const lanes=['draft','ready','running','paused','blocked','review','done','canceled'];
  const modes={patch_only:'Export a local patch.', draft_pr_mr:'Open a draft pull or merge request.', human_approval:'Require human approval before merge.', auto_merge:'Allow merge after required checks pass.'};
  const enc=encodeURIComponent;
  let project=$state(''), projectInput=$state(''), name=$state(''), title=$state(''), body=$state(''), priority=$state(0), deps=$state('');
  let id=$state(''), data=$state(null), board=$state(null), busy=$state(false), message=$state(''), failure=$state('');
  let version=0, detailVersion=0, stopped=false;
  let cards=$derived(board?.board?.cards ?? []);
  async function refresh() {
    if (!project) return;
    const token=++version;
    const next=await readAll({board:`/board?project=${enc(project)}`,settings:`/projects/${enc(project)}/settings`});
    if(token===version && !stopped) board=next;
  }
  async function detail() {
    if (!id) return;
    const token=++detailVersion, path=`/cards/${enc(id)}`;
    const next=await readAll({card:path,checks:`/checks/${enc(id)}`,attempts:path+'/attempts',events:path+'/events',workspace:path+'/workspace',budget:path+'/budget',patch:path+'/patch'});
    if(token===detailVersion && !stopped) data=next;
  }
  function select(value) { id=value; data=null; detail(); document.getElementById('detail-region')?.focus(); }
  function openProject(value) {
    project=projectInput=value.trim(); id=''; detailVersion++; data=board=null;
    title=body=deps=''; priority=0; message=failure='';
    const url=new URL(location.href); url.searchParams.set('project',project); history.replaceState(null,'',url);
    refresh();
  }
  onMount(() => {
    const initial=new URLSearchParams(location.search).get('project'); if(initial) openProject(initial);
    let timer;
    async function poll() {
      if (!document.hidden && !busy) await Promise.all([refresh(),detail()]);
      if (!stopped) timer=setTimeout(poll,5000);
    }
    timer=setTimeout(poll,5000);
    return () => { stopped=true; clearTimeout(timer); };
  });
  async function submit(fn) {
    if(busy) return;
    busy=true; failure=message='';
    try {await fn();} catch(e){failure=e.message;} finally {busy=false;}
  }
  function post(path, payload) {return api(path,{method:'POST',body:JSON.stringify(payload ?? {})});}
  function createProject(){return submit(async()=>{
    const result=await post('/projects',{name:name.trim()}); openProject(result.id); name=''; message='Project created.';
  });}
  function createCard(){return submit(async()=>{
    const result=await post(`/projects/${enc(project)}/cards`,{title:title.trim(),body,priority,dependencies:deps.split(',').map(x=>x.trim()).filter(Boolean)});
    title=body=deps=''; priority=0; id=result.id; data=null; await Promise.all([refresh(),detail()]); message='Card created.';
  });}
  function act(action){return submit(async()=>{
    await post(`/cards/${enc(id)}/${action}`); await Promise.all([refresh(),detail()]); message='Card updated.';
  });}
  function tick(){return submit(async()=>{
    const result=await post('/tick',{project_id:project}); await Promise.all([refresh(),detail()]); message=`Dispatch complete. Reserved: ${result.reserved.length}.`;
  });}
</script>

<header><b>Entropy</b><span>Operator console</span></header>
<main>
  <small>Workspace / Operations</small><h1>Work board</h1>
  <div class="project-bar">
    <form onsubmit={e=>{e.preventDefault();openProject(projectInput);}}>
      <label>Project ID<input required bind:value={projectInput} placeholder="Enter project ID"></label><button disabled={busy || !projectInput.trim()}>Open project</button>
    </form>
    <form onsubmit={e=>{e.preventDefault();createProject();}}>
      <label>New project name<input required bind:value={name} placeholder="Name the project"></label><button disabled={busy || !name.trim()}>Create project</button>
    </form>
  </div>
  <div role="status">{busy ? 'Sending request…' : message}</div>
  {#if failure}<p role="alert">{failure}</p>{/if}
  {#if !project}<section><h2>No project open</h2><p>Enter a project ID or create a project to see its cards.</p></section>
  {:else}
    <p>Project <code>{project}</code></p>
    {#if board?.errors.length}<p role="alert">{board.errors.join(' · ')}</p>{/if}
    <div class="columns"><div>
      <section>
        <div class="section-title"><h2>Status board</h2>{#if board?.board}<small>{cards.length} {cards.length===1?'card':'cards'}</small>{/if}</div>
        {#if !board}<p>Loading board…</p>{:else if !board.board}<p>Board unavailable.</p>{:else}
          <div class="lanes">{#each lanes as status}
            {@const rows=cards.filter(c=>c.status.toLowerCase()===status)}
            <div class="lane"><h3>{status} <span>{rows.length}</span></h3>
              {#each rows as card (card.id)}
                <button class="card" aria-pressed={id===card.id} disabled={busy} onclick={()=>select(card.id)}>
                  <strong>{card.title}</strong><small>Priority {card.priority}</small></button>
              {:else}<p>No cards</p>{/each}
            </div>
          {/each}</div>
        {/if}
      </section>
      <section><h2>Dispatch queue</h2><p>Controller order and reasons from the current plan.</p>
        {#if board?.board}<ol>{#each board.board.decisions as d}
          <li><b>{cards.find(c=>c.id===d.card_id)?.title ?? d.card_id}</b> · {d.decision}{d.reason ? ` — ${d.reason}` : ''}</li>
        {:else}<li class="empty">No queue decisions.</li>{/each}</ol>
        <button disabled={busy || !cards.length} onclick={tick}>Run dispatch tick</button>
        {:else}<p>{board ? 'Queue unavailable.' : 'Loading queue…'}</p>{/if}
      </section>
      <section><h2>New card</h2><form class="stack" onsubmit={e=>{e.preventDefault();createCard();}}>
        <label>Title<input required bind:value={title}></label><label>Description<textarea rows="3" bind:value={body}></textarea></label>
        <label>Priority<input required type="number" min="-2147483648" max="2147483647" step="1" bind:value={priority}></label>
        <label>Dependency IDs (comma-separated)<input bind:value={deps}></label><button disabled={busy || !title.trim()}>Create card</button>
      </form></section>
    </div><aside>
      <div id="detail-region" tabindex="-1">{#if data}<Inspector {data} {cards} {select} {busy} {act}/>
      {:else}<section><small>Card record</small><h2>Inspector</h2><p>{id ? 'Loading card…' : 'Select a card to see its evidence and actions.'}</p></section>{/if}</div>
      <section><small>Read-only</small><h2>Project settings</h2>
        {#if board?.settings}<p>Publication policy: <code>{board.settings.policy ?? 'Unavailable'}</code></p>
          <p>{modes[board.settings.policy] ?? ''}</p><p>Enforced by: {board.settings.enforced_by ?? 'Unavailable'}</p>
        {:else}<p>{board ? 'Settings unavailable.' : 'Loading settings…'}</p>{/if}
      </section>
    </aside></div>
  {/if}
</main>
