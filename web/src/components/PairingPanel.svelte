<script>
  // Control Center, Connect a phone (t_d49d563f). The Entropy Android app scans this code to fill in the
  // controller address. The code carries the address this browser is using, and nothing else: never a token,
  // a cookie or a credential (the security rule of parent card t_3d7fec3a). Any signed-in role can see it.
  // The code stays scannable in both themes: dark modules on a light tile with the QR quiet zone.
  import qrcode from 'qrcode-generator';
  import InfoNote from './InfoNote.svelte';
  import {buildPairing, qrSvg} from '../lib/pairing.js';

  // The address is what the browser already has: its own origin plus the panel base path. No request is made.
  const origin = typeof location !== 'undefined' ? location.origin : '';
  // Production chunks live in <panel base>/assets/. The build's relative './' is not a path prefix.
  const basePath = import.meta.env.PROD ? new URL('../', import.meta.url).pathname : '/';
  const pairing = buildPairing({origin, basePath});
  const qr = $derived.by(() => {
    if (!pairing.payload) return '';
    try {
      const code = qrcode(0, 'M');
      code.addData(pairing.payload);
      code.make();
      return qrSvg({count: code.getModuleCount(), isDark: (r, c) => code.isDark(r, c), label: 'QR code of the controller address'});
    } catch { return ''; }
  });
  let copyNote = $state('');
  async function copy() {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(pairing.url);
      copyNote = 'Copied the address.';
    } catch {
      copyNote = 'The browser did not allow the copy. Select the address and copy it by hand.';
    }
  }
</script>

<section class="panel" aria-labelledby="pairing-h" data-pairing>
  <header><h2 id="pairing-h">Connect a phone</h2>
    <InfoNote topic="the pairing code">The Entropy Android app scans this code to fill in the controller address.
      The code carries the address this browser is using, and nothing else: no token, no cookie, no credential.
      Sign-in still happens on the phone. The <code>entropy-controller:</code> prefix lets the app reject codes from other tools.</InfoNote></header>
  <div class="body stack">
    {#if !pairing.url}
      <p class="note bad" role="alert">The address of this page is not available, so no code is shown.</p>
    {:else}
      <p class="hint">The code below opens the controller address in the Entropy Android app.</p>
      <div class="qr-tile" data-pairing-qr>{@html qr}</div>
      <p class="hint" id="pairing-url-label">Address of this panel:</p>
      <p class="pairing-url"><code class="wrap-any" data-pairing-url>{pairing.url}</code></p>
      <div class="cluster"><button type="button" class="btn small" onclick={copy} aria-describedby="pairing-url-label" data-pairing-copy>Copy address</button></div>
      {#if copyNote}<p role="status" data-pairing-copy-note>{copyNote}</p>{/if}
      {#if pairing.loopback}
        <p class="note warn" data-pairing-loopback><b>This address is for this computer only</b> (127.0.0.1, localhost or ::1). A phone cannot reach it. Open this panel through the controller's LAN address, for example http://192.168.1.10:8080/, and scan the code again.</p>
      {/if}
      {#if pairing.insecure}
        <p class="note warn" data-pairing-insecure><b>Plain HTTP.</b> This address is not encrypted, so the phone and the controller talk in the clear. The app marks this controller as unencrypted.</p>
      {/if}
    {/if}
  </div>
</section>

<style>
  /* The tile is fixed light so the code scans in both themes; the SVG carries its own quiet zone. */
  .qr-tile { width: min(100%, 220px); border: 1px solid var(--line-soft); border-radius: var(--r-tile); overflow: hidden; }
  .qr-tile svg { display: block; width: 100%; height: auto; }
  .pairing-url { margin: 0; min-width: 0; }
</style>