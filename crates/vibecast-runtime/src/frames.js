// Frame documents run in separate heaps and exchange JSON messages.
// Never expose a child global or a receiver object across the boundary.
globalThis.__installFrames = (enqueue, messages) => {
  const channel = __frameChannel;
  delete globalThis.__frameChannel;
  const active = new WeakMap();
  const documents = new Map();
  const parentOrigin = location.origin;
  let next = 1;
  function connect(node) {
    for (const child of node.children) connect(child);
    if (node.tagName !== "IFRAME") return;
    // A connected frame retains its window proxy when the document changes.
    const slot = {};
    slot.proxy = Object.freeze({postMessage(data,target="/") { slot.send?.(data,target); }});
    active.set(node,slot);
    node.contentWindow = slot.proxy;
    navigate(node);
  }
  function close(slot) {
    documents.delete(slot.id);
    if (slot.id) channel(slot.id,"close","","",false);
    slot.id = slot.send = null;
  }
  function navigate(node) {
    const slot = active.get(node);
    if (!slot) return;
    close(slot);
    setPolicy(node,null);
    const id = slot.id = next++;
    const current = () => slot.id === id;
    const source = node.getAttribute("srcdoc");
    const sandbox = node.getAttribute("sandbox");
    const flags = (sandbox ?? "").toLowerCase().split(/\s+/);
    const opaque = sandbox != null && !flags.includes("allow-same-origin");
    const scripts = sandbox == null || flags.includes("allow-scripts");
    let url = null;
    if (source == null && node.getAttribute("src")?.trim()) {
      try {
        const parsed = new URL(node.src);
        if (parsed.href !== "about:blank") url = parsed;
      } catch {
        enqueue(()=>{ if (current()) messages.dispatch(node,new Event("error")); });
        return;
      }
    }
    const origin = opaque ? "null" : url?.origin ?? parentOrigin;
    const allow = node.allow;
    if (channel(id,"allows",url?.href ?? parentOrigin,allow,opaque) === "true")
      setPolicy(node,origin);
    const blank = source == null && !url;
    slot.send = (data,target) => {
      if (target && typeof target === "object") target = target.targetOrigin ?? "/";
      if (!scripts || blank || (target !== "*" &&
          (opaque || (target === "/" ? parentOrigin : new URL(target).origin) !== origin))) return;
      const raw = messages.json(data);
      enqueue(()=>exchange("message",raw));
    };
    function exchange(op,raw) {
      if (!current()) return;
      let replies;
      try {
        const result = channel(id,op,raw,allow,opaque);
        const batch = JSON.parse(result);
        replies = batch.messages;
        if (!Array.isArray(replies) || replies.length > 256) throw Error();
        if (batch.due !== null && !Number.isFinite(batch.due)) throw Error();
        documents.set(id,{due:batch.due,active:batch.active,pending:batch.pending,exchange});
      } catch {
        messages.dispatch(node,new Event("error"));
        return;
      }
      for (const data of replies) {
        enqueue(()=>{
          if (current()) messages.dispatch(window,new MessageEvent("message",{source:slot.proxy,origin,data}));
        });
      }
      if (op === "open" || op === "navigate") messages.dispatch(node,new Event("load"));
    }
    enqueue(()=>{
      if (scripts && !blank) exchange(url ? "navigate" : "open",url?.href ?? source);
      else if (current()) messages.dispatch(node,new Event("load"));
    });
  }
  function disconnect(node) {
    for (const child of node.children) disconnect(child);
    const slot = active.get(node);
    if (!slot) return;
    active.delete(node);
    close(slot);
    setPolicy(node,null);
    node.contentWindow = null;
  }
  const setPolicy = __bindFrames({connect,disconnect,navigate});
  delete globalThis.__bindFrames;
  connect(document);
  return {
    eme:id=>documents.get(id)?.exchange("eme",""),
    active:()=>[...documents.values()].some(item=>item.active),
    pending:()=>[...documents.values()].some(item=>item.pending),
    deadline() {
      const due = [...documents.values()].map(item=>item.due).filter(Number.isFinite);
      return due.length ? Math.min(...due) : null;
    },
    run() {
      const now = Date.now();
      for (const [id,item] of [...documents]) {
        if (item.due === null || item.due > now || documents.get(id) !== item) continue;
        item.due = null;
        item.exchange("timer","");
      }
    },
  };
};
