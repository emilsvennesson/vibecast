(() => {
  const parentOrigin = __parentOrigin;
  delete globalThis.__parentOrigin;
  const {dispatch,json} = __installMessaging(fn=>Promise.resolve().then(fn),__fireEvent);
  delete globalThis.__installMessaging;
  const outbox = [];
  const parent = Object.freeze({
    postMessage(data, target="/") {
      if (target && typeof target === "object") target = target.targetOrigin ?? "/";
      if (target === "*" || (target !== "/" && new URL(target).origin === parentOrigin))
        outbox.push(json(data));
    },
  });
  const denied = () => { throw new DOMException("Opaque origin","SecurityError"); };
  for (const name of ["sessionStorage","localStorage"])
    Object.defineProperty(globalThis,name,{get:denied});
  const navigator = {};
  if (isSecureContext) navigator.requestMediaKeySystemAccess = async () => denied();
  Object.assign(globalThis,{
    window:globalThis,self:globalThis,parent,top:parent,origin:"null",navigator,
    addEventListener:EventTarget.prototype.addEventListener.bind(globalThis),
    removeEventListener:EventTarget.prototype.removeEventListener.bind(globalThis),
  });
  Object.defineProperties(globalThis,{
    __receive:{value:raw=>dispatch(window,new MessageEvent("message",{
      data:JSON.parse(raw),origin:parentOrigin,source:parent,
    }))},
    __flush:{value:()=>"[" + outbox.splice(0).join(",") + "]"},
  });
})();
