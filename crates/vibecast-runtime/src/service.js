// Service worker registrations live only for this receiver document.
// Support lifecycle events and messaging without intercepting network traffic.
globalThis.__installServiceWorkers = (launch,enqueue,dispatch) => {
  const registrations = new Map(), agents = new WeakMap();
  const slots = new WeakMap();
  function local(input,base=location.href) {
    const url = new URL(input,base);
    if (!["http:","https:"].includes(url.protocol) || /%2f|%5c/i.test(url.pathname))
      throw TypeError("Invalid service worker URL");
    if (url.origin !== location.origin) throw new DOMException("Worker origin","SecurityError");
    url.hash = "";
    return url.href;
  }
  function change(worker,state) {
    agents.get(worker).state = state;
    dispatch(worker,new Event("statechange"));
  }
  function retire(worker) {
    if (!worker || worker.state === "redundant") return;
    agents.get(worker).terminate();
    change(worker,"redundant");
  }
  class ServiceWorker extends EventTarget {
    get state() { return agents.get(this).state; }
    get scriptURL() { return agents.get(this).scriptURL; }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      if (this.state === "redundant") throw new DOMException("Inactive worker","InvalidStateError");
      agents.get(this).post(data,options,(scope,value,failed)=>scope.serviceMessage(value,failed));
    }
  }
  class ServiceWorkerRegistration extends EventTarget {
    get scope() { return slots.get(this).scope; }
    get installing() { return slots.get(this).installing; }
    get waiting() { return slots.get(this).waiting; }
    get active() { return slots.get(this).active; }
    async unregister() {
      if (registrations.get(this.scope) !== this) return false;
      registrations.delete(this.scope);
      const state = slots.get(this);
      const workers = [state.installing,state.waiting,state.active];
      state.installing = state.waiting = state.active = null;
      workers.forEach(retire);
      return true;
    }
  }
  async function activate(reg,worker,scope) {
    const state = slots.get(reg);
    if (state.installing !== worker) return;
    try {
      dispatch(reg,new Event("updatefound"));
      await scope.lifecycle("install");
    } catch {
      if (state.installing !== worker) return;
      state.installing = null;
      if (!state.active) registrations.delete(reg.scope);
      retire(worker);
      return;
    }
    if (state.installing !== worker) return;
    state.installing = null;
    state.waiting = worker;
    change(worker,"installed");
    if (state.waiting !== worker) return;
    const previous = state.active;
    state.waiting = null;
    state.active = worker;
    retire(previous);
    if (state.active !== worker) return;
    change(worker,"activating");
    if (state.active !== worker) return;
    // Activation failure cannot roll back a completed installation.
    try { await scope.lifecycle("activate"); } catch {}
    if (state.active === worker) change(worker,"activated");
  }
  class ServiceWorkerContainer extends EventTarget {
    async getRegistration(url=location.href) {
      const href = local(url);
      let match;
      for (const [prefix,reg] of registrations)
        if (href.startsWith(prefix) && (!match || prefix.length > match.scope.length)) match = reg;
      return match;
    }
    async getRegistrations() { return [...registrations.values()]; }
    async register(script,options={}) {
      const scriptURL = local(script);
      const directory = local("./",scriptURL);
      const scope = options.scope === undefined ? directory : local(options.scope);
      if (!scope.startsWith(directory)) throw new DOMException("Worker scope","SecurityError");
      const old = registrations.get(scope);
      if (old && (old.installing ?? old.waiting ?? old.active).scriptURL === scriptURL) return old;
      const worker = new ServiceWorker();
      return new Promise((resolve,reject)=>{
        const agent = launch(scriptURL,options,"service",{
          send:data=>dispatch(this,new MessageEvent("message",{source:worker,origin:location.origin,data})),
          error:()=>reject(TypeError("Service worker script failed")),
        });
        agents.set(worker,Object.assign(agent,{scriptURL,state:"installing"}));
        agent.ready(target=>{
          let reg = registrations.get(scope);
          if (!reg) {
            reg = new ServiceWorkerRegistration();
            slots.set(reg,{scope,installing:null,waiting:null,active:null});
            registrations.set(scope,reg);
          }
          const previous = reg.installing;
          slots.get(reg).installing = worker;
          retire(previous);
          resolve(reg);
          enqueue(()=>activate(reg,worker,target));
        });
      });
    }
  }
  Object.assign(globalThis,{ServiceWorkerContainer,ServiceWorkerRegistration,ServiceWorker});
  navigator.serviceWorker = new ServiceWorkerContainer();
};
