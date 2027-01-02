// Frame documents run in separate heaps and exchange JSON messages.
// Never expose a child global or a receiver object across the boundary.
globalThis.__installFrames = (enqueue, messages) => {
  const channel = __frameChannel;
  delete globalThis.__frameChannel;
  const active = new WeakMap();
  const parentOrigin = location.origin;
  let next = 1;
  function connect(node) {
    for (const child of node.children) connect(child);
    if (node.tagName !== "IFRAME") return;
    const source = node.srcdoc ?? node.getAttribute("srcdoc");
    const sandbox = node.sandbox ?? node.getAttribute("sandbox");
    const url = source == null ? node.src : null;
    if (source == null && !url) return;
    const flags = String(sandbox ?? "").toLowerCase().split(/\s+/);
    const opaque = sandbox != null && !flags.includes("allow-same-origin");
    const scripts = sandbox == null || flags.includes("allow-scripts");
    const origin = opaque ? "null" : url ? new URL(url).origin : parentOrigin;
    const allow = node.allow;
    const id = next++;
    if (channel(id,"allows",url ?? parentOrigin,allow,opaque) === "true")
      setPolicy(node,origin);
    const current = () => active.get(node) === id;
    const proxy = Object.freeze({
      postMessage(data,target="/") {
        if (!current()) return;
        if (target && typeof target === "object") target = target.targetOrigin ?? "/";
        if (!scripts || (target !== "*" &&
            (opaque || (target === "/" ? parentOrigin : new URL(target).origin) !== origin))) return;
        const raw = messages.json(data);
        enqueue(()=>exchange("message",raw));
      },
    });
    function exchange(op,raw) {
      if (!current()) return;
      let replies;
      try {
        const result = channel(id,op,raw,allow,opaque);
        replies = JSON.parse(result);
        if (!Array.isArray(replies) || replies.length > 256) throw Error();
      } catch {
        messages.dispatch(node,new Event("error"));
        return;
      }
      for (const data of replies) {
        enqueue(()=>{
          if (current()) messages.dispatch(window,new MessageEvent("message",{source:proxy,origin,data}));
        });
      }
      if (op !== "message") messages.dispatch(node,new Event("load"));
    }
    active.set(node,id);
    node.contentWindow = proxy;
    node.contentDocument = null;
    enqueue(()=>{
      if (scripts) exchange(url ? "navigate" : "open",url ?? String(source));
      else if (current()) messages.dispatch(node,new Event("load"));
    });
  }
  function disconnect(node) {
    for (const child of node.children) disconnect(child);
    const id = active.get(node);
    if (!id) return;
    active.delete(node);
    setPolicy(node,null);
    node.contentWindow = null;
    channel(id,"close","","",false);
  }
  const setPolicy = __bindFrames({connect,disconnect});
  delete globalThis.__bindFrames;
  connect(document);
};
