// Performance Timeline (record 177): PerformanceObserver,
// performance.mark/measure/getEntries*, navigation + resource
// entries. Before this, `performance` was a bare object with
// only now(): bing.com threw "PerformanceObserver is not
// defined" and every github.com module died at line 1 on
// `performance.mark(...)`.
//
// Entries are real: marks/measures the page makes, resource
// entries for fetch()/XHR completions (reported by the Rust
// bindings through __plutoAddResourceEntry), and one
// navigation entry whose lifecycle fields fill in as
// DOMContentLoaded/load fire. Subresource loads (script/css/
// img through the page loader) do not produce resource
// entries yet, and paint/longtask/layout-shift are not
// produced at all — supportedEntryTypes lists only what is
// actually generated, never a faked superset.
(() => {
  const perf = globalThis.performance;
  if (!perf || typeof perf.now !== "function") return;
  if (perf.__plutoTimeline) return;
  Object.defineProperty(perf, "__plutoTimeline", { value: true });
  if (typeof perf.timeOrigin !== "number") {
    perf.timeOrigin = Date.now() - perf.now();
  }

  const SUPPORTED = ["mark", "measure", "navigation", "resource"];
  const entries = [];
  const observers = new Set();
  let resourceBufferSize = 150;

  class PerformanceEntry {
    constructor(name, entryType, startTime, duration) {
      if (new.target === PerformanceEntry) {
        throw new TypeError("Illegal constructor");
      }
      this.name = String(name);
      this.entryType = String(entryType);
      this.startTime = Number(startTime) || 0;
      this.duration = Number(duration) || 0;
    }
    toJSON() {
      return {
        name: this.name,
        entryType: this.entryType,
        startTime: this.startTime,
        duration: this.duration,
      };
    }
  }
  class PerformanceMark extends PerformanceEntry {
    constructor(name, options) {
      const opts = options || {};
      super(
        name,
        "mark",
        opts.startTime !== undefined ? opts.startTime : perf.now(),
        0,
      );
      this.detail = opts.detail !== undefined ? opts.detail : null;
    }
    toJSON() {
      return { ...super.toJSON(), detail: this.detail };
    }
  }
  class PerformanceMeasure extends PerformanceEntry {
    constructor(name, startTime, duration, detail) {
      super(name, "measure", startTime, duration);
      this.detail = detail !== undefined ? detail : null;
    }
    toJSON() {
      return { ...super.toJSON(), detail: this.detail };
    }
  }
  class PerformanceResourceTiming extends PerformanceEntry {
    constructor(name, initiatorType, startTime, duration, transferSize) {
      super(name, "resource", startTime, duration);
      this.initiatorType = String(initiatorType || "");
      this.nextHopProtocol = "";
      this.renderBlockingStatus = "non-blocking";
      this.workerStart = 0;
      this.redirectStart = 0;
      this.redirectEnd = 0;
      this.fetchStart = this.startTime;
      this.domainLookupStart = 0;
      this.domainLookupEnd = 0;
      this.connectStart = 0;
      this.connectEnd = 0;
      this.secureConnectionStart = 0;
      this.requestStart = this.startTime;
      this.responseStart = 0;
      this.responseEnd = this.startTime + this.duration;
      this.transferSize = transferSize || 0;
      this.encodedBodySize = 0;
      this.decodedBodySize = 0;
      this.responseStatus = 0;
    }
    toJSON() {
      return {
        ...super.toJSON(),
        initiatorType: this.initiatorType,
        nextHopProtocol: this.nextHopProtocol,
        renderBlockingStatus: this.renderBlockingStatus,
        workerStart: this.workerStart,
        redirectStart: this.redirectStart,
        redirectEnd: this.redirectEnd,
        fetchStart: this.fetchStart,
        domainLookupStart: this.domainLookupStart,
        domainLookupEnd: this.domainLookupEnd,
        connectStart: this.connectStart,
        connectEnd: this.connectEnd,
        secureConnectionStart: this.secureConnectionStart,
        requestStart: this.requestStart,
        responseStart: this.responseStart,
        responseEnd: this.responseEnd,
        transferSize: this.transferSize,
        encodedBodySize: this.encodedBodySize,
        decodedBodySize: this.decodedBodySize,
        responseStatus: this.responseStatus,
      };
    }
  }
  class PerformanceNavigationTiming extends PerformanceResourceTiming {
    constructor() {
      super("", "navigation", 0, 0, 0);
      this.entryType = "navigation";
      this.type = "navigate";
      this.redirectCount = 0;
      this.unloadEventStart = 0;
      this.unloadEventEnd = 0;
      this.domInteractive = 0;
      this.domContentLoadedEventStart = 0;
      this.domContentLoadedEventEnd = 0;
      this.domComplete = 0;
      this.loadEventStart = 0;
      this.loadEventEnd = 0;
    }
  }

  function queueEntry(entry) {
    if (entry.entryType === "resource") {
      const resources = entries.filter((e) => e.entryType === "resource");
      if (resources.length >= resourceBufferSize) {
        // Buffer full: oldest resource entry is dropped, as
        // the spec's buffer-full handling permits.
        const idx = entries.indexOf(resources[0]);
        if (idx >= 0) entries.splice(idx, 1);
      }
    }
    entries.push(entry);
    for (const observer of [...observers]) {
      if (!observer.__types.has(entry.entryType)) continue;
      observer.__queue.push(entry);
      observer.__schedule();
    }
  }

  function entryList(list) {
    return {
      getEntries: () => [...list],
      getEntriesByType: (type) => list.filter((e) => e.entryType === type),
      getEntriesByName: (name, type) =>
        list.filter(
          (e) => e.name === name && (type === undefined || e.entryType === type),
        ),
    };
  }

  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== "function") {
        throw new TypeError("PerformanceObserver callback must be a function");
      }
      this.__callback = callback;
      this.__types = new Set();
      this.__queue = [];
      this.__scheduled = false;
    }
    static get supportedEntryTypes() {
      return Object.freeze([...SUPPORTED]);
    }
    observe(options) {
      const opts = options || {};
      const hasTypes = opts.entryTypes !== undefined;
      const hasType = opts.type !== undefined;
      if (hasTypes && hasType) {
        throw new TypeError(
          "PerformanceObserver.observe: entryTypes and type cannot both be specified",
        );
      }
      if (hasTypes && opts.buffered) {
        throw new TypeError(
          "PerformanceObserver.observe: buffered cannot be used with entryTypes",
        );
      }
      let types;
      if (hasTypes) {
        types = [...opts.entryTypes].filter((t) => SUPPORTED.includes(t));
      } else if (hasType) {
        if (!SUPPORTED.includes(opts.type)) return;
        types = [opts.type];
      } else {
        throw new TypeError(
          "PerformanceObserver.observe: entryTypes or type is required",
        );
      }
      for (const t of types) this.__types.add(t);
      observers.add(this);
      if (opts.buffered) {
        for (const entry of entries) {
          if (this.__types.has(entry.entryType)) this.__queue.push(entry);
        }
        if (this.__queue.length) this.__schedule();
      }
    }
    disconnect() {
      this.__types.clear();
      this.__queue = [];
      observers.delete(this);
    }
    takeRecords() {
      const records = this.__queue;
      this.__queue = [];
      return records;
    }
    __schedule() {
      if (this.__scheduled) return;
      this.__scheduled = true;
      queueMicrotask(() => {
        this.__scheduled = false;
        if (!this.__queue.length) return;
        const records = this.__queue;
        this.__queue = [];
        try {
          this.__callback.call(this, entryList(records), this);
        } catch (e) {
          // Observer callback errors are reported, not fatal
          // to the timeline (same shape as other observers).
          if (typeof reportError === "function") reportError(e);
          else console.error(e);
        }
      });
    }
  }

  function resolveTimestamp(value, fallback) {
    if (value === undefined || value === null) return fallback;
    if (typeof value === "number") return value;
    const name = String(value);
    if (name === "navigationStart") return 0;
    const marks = entries.filter(
      (e) => e.entryType === "mark" && e.name === name,
    );
    if (marks.length) return marks[marks.length - 1].startTime;
    const nav = entries.find((e) => e.entryType === "navigation");
    if (nav && typeof nav[name] === "number") return nav[name];
    if (typeof DOMException === "function") {
      throw new DOMException(
        `The mark '${name}' does not exist.`,
        "SyntaxError",
      );
    }
    const err = new Error(`The mark '${name}' does not exist.`);
    err.name = "SyntaxError";
    throw err;
  }

  perf.mark = function mark(name, options) {
    const entry = new PerformanceMark(name, options);
    queueEntry(entry);
    return entry;
  };
  perf.measure = function measure(name, startOrOptions, endMark) {
    let startTime;
    let endTime;
    let detail = null;
    if (startOrOptions && typeof startOrOptions === "object") {
      const opts = startOrOptions;
      detail = opts.detail !== undefined ? opts.detail : null;
      if (opts.duration !== undefined) {
        if (opts.start !== undefined && opts.end !== undefined) {
          throw new TypeError(
            "performance.measure: start, end, and duration cannot all be specified",
          );
        }
        if (opts.start !== undefined) {
          startTime = resolveTimestamp(opts.start, 0);
          endTime = startTime + Number(opts.duration);
        } else if (opts.end !== undefined) {
          endTime = resolveTimestamp(opts.end, perf.now());
          startTime = endTime - Number(opts.duration);
        } else {
          endTime = perf.now();
          startTime = endTime - Number(opts.duration);
        }
      } else {
        startTime = resolveTimestamp(opts.start, 0);
        endTime = resolveTimestamp(opts.end, perf.now());
      }
    } else {
      startTime = resolveTimestamp(startOrOptions, 0);
      endTime = resolveTimestamp(endMark, perf.now());
    }
    const entry = new PerformanceMeasure(
      name,
      startTime,
      endTime - startTime,
      detail,
    );
    queueEntry(entry);
    return entry;
  };
  perf.clearMarks = function clearMarks(name) {
    for (let i = entries.length - 1; i >= 0; i--) {
      if (
        entries[i].entryType === "mark" &&
        (name === undefined || entries[i].name === name)
      ) {
        entries.splice(i, 1);
      }
    }
  };
  perf.clearMeasures = function clearMeasures(name) {
    for (let i = entries.length - 1; i >= 0; i--) {
      if (
        entries[i].entryType === "measure" &&
        (name === undefined || entries[i].name === name)
      ) {
        entries.splice(i, 1);
      }
    }
  };
  perf.getEntries = function getEntries() {
    return [...entries].sort((a, b) => a.startTime - b.startTime);
  };
  perf.getEntriesByType = function getEntriesByType(type) {
    return perf.getEntries().filter((e) => e.entryType === type);
  };
  perf.getEntriesByName = function getEntriesByName(name, type) {
    return perf
      .getEntries()
      .filter(
        (e) => e.name === name && (type === undefined || e.entryType === type),
      );
  };
  perf.clearResourceTimings = function clearResourceTimings() {
    for (let i = entries.length - 1; i >= 0; i--) {
      if (entries[i].entryType === "resource") entries.splice(i, 1);
    }
  };
  perf.setResourceTimingBufferSize = function setResourceTimingBufferSize(size) {
    resourceBufferSize = Math.max(0, Number(size) >>> 0);
  };
  perf.toJSON = function toJSON() {
    return { timeOrigin: perf.timeOrigin };
  };

  // Rust-side hook: fetch()/XHR completions report real
  // resource entries here.
  Object.defineProperty(perf, "__plutoAddResourceEntry", {
    writable: true, configurable: true,
    value: (name, initiatorType, startTime, duration, transferSize, status) => {
      const entry = new PerformanceResourceTiming(
        name,
        initiatorType,
        startTime,
        duration,
        transferSize,
      );
      entry.responseStatus = status || 0;
      queueEntry(entry);
    },
  });

  // Navigation entry (page realms only): lifecycle fields
  // fill in as the document loads. Bindings install before
  // the host document attaches, so this is lazy: attempted
  // on a microtask and again on first timeline use, both
  // long before DOMContentLoaded dispatch.
  let navEntry = null;
  let navAttempted = false;
  function ensureNavigation() {
    if (navEntry || navAttempted) return;
    try {
      if (typeof document === "undefined") {
        navAttempted = true;
        return;
      }
      const nav = new PerformanceNavigationTiming();
      const fillName = () => {
        try {
          nav.name = String(location.href);
        } catch (_) {}
      };
      fillName();
      document.addEventListener(
        "DOMContentLoaded",
        () => {
          fillName();
          const t = perf.now();
          nav.domInteractive = t;
          nav.domContentLoadedEventStart = t;
          nav.domContentLoadedEventEnd = t;
          for (const observer of [...observers]) {
            if (observer.__types.has("navigation")) {
              observer.__queue.push(nav);
              observer.__schedule();
            }
          }
        },
        { once: true },
      );
      addEventListener(
        "load",
        () => {
          fillName();
          const t = perf.now();
          nav.domComplete = t;
          nav.loadEventStart = t;
          nav.loadEventEnd = t;
          nav.duration = t;
        },
        { once: true },
      );
      navEntry = nav;
      entries.push(nav);
    } catch (_) {
      // No document attached yet; a later timeline call
      // retries (navAttempted stays false).
    }
  }
  if (typeof queueMicrotask === "function") queueMicrotask(ensureNavigation);
  const origGetEntries = perf.getEntries;
  perf.getEntries = function getEntries() {
    ensureNavigation();
    return origGetEntries();
  };
  // Record 180 (YouTube): getEntriesByType/ByName must also
  // materialise the navigation entry — an early inline script
  // reading getEntriesByType('navigation')[0].responseStart
  // got undefined[0] before the microtask ran.
  const origGetEntriesByType = perf.getEntriesByType;
  perf.getEntriesByType = function getEntriesByType(type) {
    ensureNavigation();
    return origGetEntriesByType(type);
  };
  const origGetEntriesByName = perf.getEntriesByName;
  perf.getEntriesByName = function getEntriesByName(name, type) {
    ensureNavigation();
    return origGetEntriesByName(name, type);
  };

  // Record 180 (YouTube): legacy `performance.timing` /
  // `performance.navigation` did not exist; YouTube's first
  // inline script read `performance.timing.responseStart`
  // and threw. Fields are epoch-ms derived live from the
  // navigation entry + timeOrigin (0 while unknown, per the
  // legacy spec), never invented measurements.
  if (!perf.timing) {
    const epoch = (rel) =>
      rel && rel > 0 ? Math.round(perf.timeOrigin + rel) : 0;
    const timing = {};
    const fields = {
      navigationStart: () => Math.round(perf.timeOrigin),
      unloadEventStart: () => epoch(navEntry && navEntry.unloadEventStart),
      unloadEventEnd: () => epoch(navEntry && navEntry.unloadEventEnd),
      redirectStart: () => epoch(navEntry && navEntry.redirectStart),
      redirectEnd: () => epoch(navEntry && navEntry.redirectEnd),
      fetchStart: () => Math.round(perf.timeOrigin),
      domainLookupStart: () =>
        epoch(navEntry && navEntry.domainLookupStart) ||
        Math.round(perf.timeOrigin),
      domainLookupEnd: () =>
        epoch(navEntry && navEntry.domainLookupEnd) ||
        Math.round(perf.timeOrigin),
      connectStart: () =>
        epoch(navEntry && navEntry.connectStart) ||
        Math.round(perf.timeOrigin),
      connectEnd: () =>
        epoch(navEntry && navEntry.connectEnd) ||
        Math.round(perf.timeOrigin),
      secureConnectionStart: () =>
        epoch(navEntry && navEntry.secureConnectionStart),
      requestStart: () =>
        epoch(navEntry && navEntry.requestStart) ||
        Math.round(perf.timeOrigin),
      responseStart: () =>
        epoch(navEntry && navEntry.responseStart) ||
        Math.round(perf.timeOrigin),
      responseEnd: () => epoch(navEntry && navEntry.responseEnd),
      domLoading: () => Math.round(perf.timeOrigin),
      domInteractive: () => epoch(navEntry && navEntry.domInteractive),
      domContentLoadedEventStart: () =>
        epoch(navEntry && navEntry.domContentLoadedEventStart),
      domContentLoadedEventEnd: () =>
        epoch(navEntry && navEntry.domContentLoadedEventEnd),
      domComplete: () => epoch(navEntry && navEntry.domComplete),
      loadEventStart: () => epoch(navEntry && navEntry.loadEventStart),
      loadEventEnd: () => epoch(navEntry && navEntry.loadEventEnd),
    };
    for (const [name, get] of Object.entries(fields)) {
      Object.defineProperty(timing, name, { enumerable: true, get });
    }
    timing.toJSON = function toJSON() {
      const out = {};
      for (const name of Object.keys(fields)) out[name] = timing[name];
      return out;
    };
    perf.timing = timing;
  }
  if (!perf.navigation) {
    perf.navigation = {
      type: 0,
      redirectCount: 0,
      toJSON() {
        return { type: this.type, redirectCount: this.redirectCount };
      },
    };
  }

  globalThis.PerformanceEntry = PerformanceEntry;
  globalThis.PerformanceMark = PerformanceMark;
  globalThis.PerformanceMeasure = PerformanceMeasure;
  globalThis.PerformanceResourceTiming = PerformanceResourceTiming;
  globalThis.PerformanceNavigationTiming = PerformanceNavigationTiming;
  globalThis.PerformanceObserver = PerformanceObserver;
})();

  // `reportError` (record 177, github.com modules): report
  // an exception to the global error handler — dispatch an
  // `error` event carrying it; if not canceled, log it.
  if (typeof globalThis.reportError !== "function") {
    globalThis.reportError = function reportError(error) {
      let canceled = false;
      try {
        const event =
          typeof ErrorEvent === "function"
            ? new ErrorEvent("error", {
                error,
                message: error && error.message ? String(error.message) : String(error),
                cancelable: true,
              })
            : null;
        if (event) canceled = !globalThis.dispatchEvent(event);
      } catch (_) {}
      if (!canceled && typeof console !== "undefined" && console.error) {
        console.error(error);
      }
    };
  }
