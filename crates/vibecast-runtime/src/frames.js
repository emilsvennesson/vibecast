// Inline sandbox documents with an opaque origin can exchange JSON messages.
// Never expose a child global or a receiver object across the boundary.
globalThis.__installFrames = (enqueue, messages) => {
  const channel = __frameChannel;
  delete globalThis.__frameChannel;
  const active = new WeakMap();
  let next = 1;
  function connect(node) {
    for (const child of node.children) connect(child);
    if (node.tagName !== "IFRAME") return;
    const source = node.srcdoc ?? node.getAttribute("srcdoc");
    const sandbox = node.sandbox ?? node.getAttribute("sandbox");
    if (source == null || sandbox == null) return;
    const flags = String(sandbox).toLowerCase().split(/\s+/);
    if (flags.includes("allow-same-origin")) return;
    const scripts = flags.includes("allow-scripts");
    const id = next++;
    const current = () => active.get(node) === id;
    const proxy = Object.freeze({
      postMessage(data,target="/") {
        if (!current()) return;
        if (target && typeof target === "object") target = target.targetOrigin ?? "/";
        // Only a wildcard can address an opaque origin.
        if (target !== "*" || !scripts) return;
        const raw = messages.json(data);
        enqueue(()=>exchange("message",raw));
      },
    });
    function exchange(op,raw) {
      if (!current()) return;
      let replies;
      try {
        const result = channel(id,op,raw);
        replies = JSON.parse(result);
        if (!Array.isArray(replies) || replies.length > 256) throw Error();
      } catch {
        messages.dispatch(node,new Event("error"));
        return;
      }
      for (const data of replies) {
        enqueue(()=>{
          if (current()) messages.dispatch(window,new MessageEvent("message",{source:proxy,origin:"null",data}));
        });
      }
      if (op === "open") messages.dispatch(node,new Event("load"));
    }
    active.set(node,id);
    node.contentWindow = proxy;
    node.contentDocument = null;
    enqueue(()=>{
      if (scripts) exchange("open",String(source));
      else if (current()) messages.dispatch(node,new Event("load"));
    });
  }
  function disconnect(node) {
    for (const child of node.children) disconnect(child);
    const id = active.get(node);
    if (!id) return;
    active.delete(node);
    node.contentWindow = null;
    channel(id,"close","");
  }
  __bindFrames({connect,disconnect});
  delete globalThis.__bindFrames;
  connect(document);
};
