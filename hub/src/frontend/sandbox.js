(function(){
  try {
    Object.defineProperty(window, "__RUSTPROBE_SANDBOX__", { value: true, configurable: false, writable: false })
  } catch {}
  function memoryStorage() {
    let data = Object.create(null)
    return {
      get length() { return Object.keys(data).length },
      key(i) {
        const keys = Object.keys(data)
        return i >= 0 && i < keys.length ? keys[i] : null
      },
      getItem(k) {
        return Object.prototype.hasOwnProperty.call(data, k) ? data[k] : null
      },
      setItem(k, v) { data[String(k)] = String(v) },
      removeItem(k) { delete data[k] },
      clear() { data = Object.create(null) },
    }
  }

  for (const name of ["localStorage", "sessionStorage"]) {
    try {
      window[name].getItem("_")
    } catch {
      try {
        Object.defineProperty(window, name, { value: memoryStorage(), configurable: true })
      } catch {}
    }
  }

  for (const method of ["pushState", "replaceState"]) {
    const original = history[method]
    if (typeof original !== "function") continue
    history[method] = function(state, title, url) {
      try {
        return original.apply(this, arguments)
      } catch {
        const hash = url == null ? "" : String(url)
        if (hash.startsWith("#")) {
          try { location.hash = hash } catch {}
        }
      }
    }
  }
})()
