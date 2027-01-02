(() => {
  const parentOrigin = __parentOrigin;
  delete globalThis.__parentOrigin;
  delete globalThis.__videoCounts;
  const {dispatch,json} = __installMessaging(fn=>Promise.resolve().then(fn),__fireEvent);
  delete globalThis.__installMessaging;
  const outbox = [];
  const timers = __timers;
  delete globalThis.__timers;
  const same = origin === parentOrigin;
  const parent = Object.freeze({
    postMessage(data, target="/") {
      if (target && typeof target === "object") target = target.targetOrigin ?? "/";
      if (target === "*" || (target === "/" ? same : new URL(target).origin === parentOrigin))
        outbox.push(json(data));
    },
  });
  const denied = () => { throw new DOMException("Opaque origin","SecurityError"); };
  if (origin === "null") for (const name of ["sessionStorage","localStorage"])
    Object.defineProperty(globalThis,name,{get:denied});
  class Navigator { constructor() { throw TypeError("Illegal constructor"); } }
  const navigator = Object.create(Navigator.prototype);
  Object.assign(globalThis,{
    window:globalThis,self:globalThis,parent,top:parent,Navigator,navigator,
    addEventListener:EventTarget.prototype.addEventListener.bind(globalThis),
    removeEventListener:EventTarget.prototype.removeEventListener.bind(globalThis),
  });
  Object.defineProperties(globalThis,{
    __receive:{value:raw=>dispatch(window,new MessageEvent("message",{
      data:JSON.parse(raw),origin:parentOrigin,source:parent,
    }))},
    __runTimers:{value:timers.run},
    __flush:{value:()=>{
      const active = !!globalThis.__emeActive?.(), pending = !!globalThis.__emePending?.();
      return `{"due":${timers.deadline()},"active":${active},"pending":${pending},"messages":[${outbox.splice(0).join(",")}]}`;
    }},
  });
})();
