(() => {
  const hash = location.hash;
  try { history.replaceState(null, '', location.pathname); } catch {}
  const message = { kind: 'miref-auth', hash };
  try { window.opener?.postMessage(message, location.origin); } catch {}
  try {
    if (typeof BroadcastChannel === 'function') {
      const channel = new BroadcastChannel('miref-auth');
      channel.postMessage(message);
      channel.close();
    }
  } finally {
    window.close();
  }
})();
