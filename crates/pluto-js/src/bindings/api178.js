// Record 178: deep JS API surface.
//
// Installed in every realm (page, dedicated worker, service
// worker) after the Rust bindings, so it can patch prototypes
// the Rust side created and fill gaps with real JS
// implementations. `globalThis.__pluto_realm` is set by the
// Rust installer to 'page' | 'worker' | 'sw' before this runs;
// page-only surface (document/element patches) is guarded on
// the presence of `document` rather than the flag, so a worker
// realm simply skips it.
//
// Rules: define only what is absent, never stub — everything
// here does the real thing within stated limits (see
// ARCHITECTURE.md Record 178).
(() => {
  'use strict';
  const G = globalThis;
  const realm = G.__pluto_realm || 'page';
  // Google's Wiz/One Google Bar swallows errors into
  // window._DumpException; wrap the assignment so each
  // dumped error also reaches the console drain, then
  // call through unchanged (tok-js prelude mirrors).
  if (realm === 'page') {
    let dumpHandler = undefined;
    const hostConsoleError = console.error;
    try {
      Object.defineProperty(G, '_DumpException', {
        enumerable: true, configurable: true,
        get: () => dumpHandler,
        set: (fn) => {
          if (typeof fn !== 'function') { dumpHandler = fn; return; }
          const original = fn;
          dumpHandler = function (error) {
            try {
              const msg = error && error.message
                ? String(error.message) : String(error);
              const stack = error && error.stack
                ? ' ' + String(error.stack) : '';
              hostConsoleError.call(console, '[pluto] _DumpException: ' + msg + stack);
            } catch (e) { /* logging never breaks the handler */ }
            return original.apply(this, arguments);
          };
        },
      });
    } catch (e) { /* frozen global: leave absent */ }
  }
  const def = (obj, name, value) => {
    if (obj && !(name in obj)) {
      try {
        Object.defineProperty(obj, name, {
          value, writable: true, configurable: true,
        });
      } catch (e) { /* frozen host object: leave absent */ }
    }
  };
  const defGet = (obj, name, get, set) => {
    if (obj && !(name in obj)) {
      try {
        Object.defineProperty(obj, name, {
          get, set, configurable: true, enumerable: true,
        });
      } catch (e) { /* leave absent */ }
    }
  };
  const illegal = (name) => function () {
    throw new TypeError(name + ' constructor: Illegal constructor');
  };
  // EventTarget-ish listener table for objects whose host
  // prototype chain cannot be subclassed reliably (record 176
  // lesson). Returns {add, remove, fire, setHandler}.
  const listenerTable = (self, types) => {
    const table = new Map();
    const handlers = new Map();
    let seq = 0;
    const list = (t) => {
      if (!table.has(t)) table.set(t, []);
      return table.get(t);
    };
    return {
      add(type, fn, opts) {
        if (typeof fn !== 'function') return;
        const once = !!(opts && opts.once);
        const l = list(String(type));
        if (!l.some((e) => e.fn === fn)) l.push({ fn, once, seq: seq++ });
      },
      remove(type, fn) {
        const l = table.get(String(type));
        if (l) {
          const i = l.findIndex((e) => e.fn === fn);
          if (i >= 0) l.splice(i, 1);
        }
      },
      setHandler(type, fn) {
        if (fn) handlers.set(String(type), { fn, seq: seq++ });
        else handlers.delete(String(type));
      },
      fire(type, event) {
        const ev = event || new Event(type);
        try { Object.defineProperty(ev, 'target', { value: self }); } catch (e) {}
        try { Object.defineProperty(ev, 'currentTarget', { value: self }); } catch (e) {}
        const entries = (table.get(String(type)) || []).slice();
        const tracked = handlers.get(String(type));
        if (tracked) entries.push({ fn: tracked.fn, once: false, seq: tracked.seq });
        else {
          const handler = self['on' + type];
          if (typeof handler === 'function') entries.unshift({ fn: handler, once: false, seq: -1 });
        }
        entries.sort((a, b) => a.seq - b.seq);
        for (const e of entries) {
          try { e.fn.call(self, ev); } catch (err) { G.reportError && G.reportError(err); }
          if (e.once) this.remove(type, e.fn);
        }
        return !ev.defaultPrevented;
      },
    };
  };
  const wireListeners = (obj, types, trackHandlers) => {
    const lt = listenerTable(obj, types);
    obj.addEventListener = (t, f, o) => lt.add(t, f, o);
    obj.removeEventListener = (t, f) => lt.remove(t, f);
    obj.dispatchEvent = (ev) => lt.fire(ev.type, ev);
    for (const t of types || []) {
      if (trackHandlers) {
        let handler = typeof obj['on' + t] === 'function' ? obj['on' + t] : null;
        if (handler) lt.setHandler(t, handler);
        Object.defineProperty(obj, 'on' + t, {
          get: () => handler,
          set: (fn) => {
            handler = typeof fn === 'function' ? fn : null;
            lt.setHandler(t, handler);
          },
          configurable: true, enumerable: true,
        });
      } else if (!('on' + t in obj)) obj['on' + t] = null;
    }
    return lt;
  };

  // ------------------------------------------- Realm prerequisites
  // Worker/service-worker realms are thinner than the page:
  // no AbortController, possibly no DOMException or
  // structuredClone. Define real versions when absent so the
  // sections below (and site worker code) work everywhere.
  if (typeof G.DOMException === 'undefined') {
    G.DOMException = class DOMException extends Error {
      constructor(message, name) {
        super(message || '');
        this.name = name || 'Error';
      }
    };
  }
  if (typeof G.AbortController === 'undefined') {
    class AbortSignal {
      constructor() {
        this.aborted = false;
        this._reason = undefined;
        this.onabort = null;
        this._lt = listenerTable(this, ['abort']);
      }
      get reason() {
        return this.aborted ? this._reason : undefined;
      }
      addEventListener(t, f, o) { this._lt.add(t, f, o); }
      removeEventListener(t, f) { this._lt.remove(t, f); }
      dispatchEvent(ev) { return this._lt.fire(ev.type, ev); }
      throwIfAborted() { if (this.aborted) throw this.reason; }
      _abort(reason) {
        if (this.aborted) return;
        this.aborted = true;
        this._reason = reason !== undefined ? reason
          : new DOMException('signal is aborted without reason',
              'AbortError');
        this._lt.fire('abort', new Event('abort'));
      }
    }
    G.AbortSignal = AbortSignal;
    G.AbortController = class AbortController {
      constructor() {
        // defineProperty: the wrap below installs a
        // getter-only prototype `signal` accessor.
        Object.defineProperty(this, 'signal', {
          value: new AbortSignal(), writable: true,
          enumerable: true, configurable: true,
        });
      }
      abort(reason) { this.signal._abort(reason); }
    };
  }
  if (typeof G.structuredClone === 'undefined') {
    const clone = (v, seen) => {
      if (v === null || typeof v !== 'object') {
        if (typeof v === 'function' || typeof v === 'symbol') {
          throw new DOMException('could not be cloned',
            'DataCloneError');
        }
        return v;
      }
      if (seen.has(v)) return seen.get(v);
      let out;
      if (v instanceof Date) out = new Date(v.getTime());
      else if (v instanceof RegExp) out = new RegExp(v.source, v.flags);
      else if (v instanceof ArrayBuffer) out = v.slice(0);
      else if (ArrayBuffer.isView(v)) {
        out = v instanceof DataView
          ? new DataView(v.buffer.slice(v.byteOffset,
              v.byteOffset + v.byteLength))
          : new v.constructor(v);
      } else if (v instanceof Map) {
        out = new Map(); seen.set(v, out);
        for (const [k, val] of v) out.set(clone(k, seen), clone(val, seen));
        return out;
      } else if (v instanceof Set) {
        out = new Set(); seen.set(v, out);
        for (const val of v) out.add(clone(val, seen));
        return out;
      } else if (Array.isArray(v)) out = [];
      else out = {};
      seen.set(v, out);
      if (Array.isArray(v) || out.constructor === Object) {
        for (const k of Object.keys(v)) out[k] = clone(v[k], seen);
      }
      return out;
    };
    G.structuredClone = (value) => clone(value, new Map());
  }

  // ---------------------------------------------------------- Intl
  // QuickJS-NG ships no Intl. Real en-US formatting only
  // (Stage 1C: supportedLocalesOf returns only en/en-US
  // requests and resolvedOptions().locale is always
  // 'en-US', matching what actually formats; requested
  // tags are still validated). Date/number semantics
  // follow ECMA-402 option handling for the options
  // sites actually pass. tail_family.js installs the
  // shared Intl over this one in both engines; this is
  // the honest fallback.
  if (typeof G.Intl === 'undefined') {
    const MONTHS = ['January','February','March','April','May','June','July',
      'August','September','October','November','December'];
    const MONTHS_S = ['Jan','Feb','Mar','Apr','May','Jun','Jul','Aug','Sep','Oct','Nov','Dec'];
    const DAYS = ['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'];
    const DAYS_S = ['Sun','Mon','Tue','Wed','Thu','Fri','Sat'];
    const pad = (n, w) => String(Math.abs(n)).padStart(w || 2, '0');
    const localeOf = (locales) => {
      if (!locales) return 'en-US';
      const first = Array.isArray(locales) ? locales[0] : locales;
      return first ? String(first) : 'en-US';
    };
    const canonical = (tag) => {
      const parts = String(tag).replace(/_/g, '-').split('-');
      if (!/^[a-zA-Z]{2,8}$/.test(parts[0])) {
        throw new RangeError('Incorrect locale information provided');
      }
      return parts.map((p, i) => {
        if (i === 0) return p.toLowerCase();
        if (/^[a-zA-Z]{4}$/.test(p)) return p[0].toUpperCase() + p.slice(1).toLowerCase();
        if (/^[a-zA-Z]{2}$/.test(p) || /^[0-9]{3}$/.test(p)) return p.toUpperCase();
        return p.toLowerCase();
      }).join('-');
    };
    const resolveLocale = (locales) => {
      canonical(localeOf(locales)); // validate
      return 'en-US';
    };
    const supportedLocales = (locales) => {
      const list = Array.isArray(locales) ? locales : [locales];
      return list.filter(Boolean).map(canonical)
        .filter((tag) => tag === 'en' || tag === 'en-US');
    };

    class DateTimeFormat {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        const o = options || {};
        this._o = o;
        // ECMA-402: if no date/time fields and no styles, default
        // to year/month/day numeric.
        const fields = ['weekday','era','year','month','day','dayPeriod',
          'hour','minute','second','fractionalSecondDigits','timeZoneName'];
        this._hasFields = fields.some((f) => o[f] !== undefined);
        if (o.dateStyle && !['full','long','medium','short'].includes(o.dateStyle)) {
          throw new RangeError('Invalid dateStyle: ' + o.dateStyle);
        }
        if (o.timeStyle && !['full','long','medium','short'].includes(o.timeStyle)) {
          throw new RangeError('Invalid timeStyle: ' + o.timeStyle);
        }
        this.format = this.format.bind(this);
      }
      resolvedOptions() {
        const o = this._o;
        const out = {
          locale: this._locale, calendar: 'gregory',
          numberingSystem: 'latn',
          timeZone: o.timeZone || Intl.DateTimeFormat()._tzName(),
          hourCycle: o.hour12 === false ? 'h23' : 'h12',
        };
        if (o.dateStyle) out.dateStyle = o.dateStyle;
        if (o.timeStyle) out.timeStyle = o.timeStyle;
        for (const f of ['weekday','year','month','day','hour','minute','second']) {
          if (o[f]) out[f] = o[f];
        }
        return out;
      }
      _tzName() {
        try {
          return Intl.DateTimeFormat().resolvedOptions().timeZone;
        } catch (e) { return 'UTC'; }
      }
      _parts(date) {
        const o = this._o;
        const utc = o.timeZone === 'UTC' || o.timeZone === 'Etc/UTC' ||
          o.timeZone === 'GMT';
        const g = (fn) => utc ? date['getUTC' + fn]() : date['get' + fn]();
        const year = g('FullYear'), month = g('Month'), day = g('Date');
        const weekday = g('Day');
        let hour = g('Hours');
        const minute = g('Minutes'), second = g('Seconds');
        const parts = [];
        const push = (type, value) => parts.push({ type, value: String(value) });
        const lit = (value) => parts.push({ type: 'literal', value });
        const hour12 = o.hour12 !== false && o.hourCycle !== 'h23' &&
          o.hourCycle !== 'h24';
        const hourStr = () => {
          let h = hour;
          if (hour12) { h = h % 12; if (h === 0) h = 12; }
          return o.hour === '2-digit' ? pad(h) : String(h);
        };
        const dayPeriod = () => (hour < 12 ? 'AM' : 'PM');
        const monthStr = (style) => {
          if (style === 'long') return MONTHS[month];
          if (style === 'short') return MONTHS_S[month];
          if (style === 'narrow') return MONTHS[month][0];
          if (style === '2-digit') return pad(month + 1);
          return String(month + 1);
        };
        const datePart = (style) => {
          // style: full|long|medium|short (dateStyle) or fields.
          if (style === 'full' || style === 'long') {
            if (style === 'full') { push('weekday', DAYS[weekday]); lit(', '); }
            push('month', MONTHS[month]); lit(' ');
            push('day', day); lit(', '); push('year', year);
          } else if (style === 'medium') {
            push('month', MONTHS_S[month]); lit(' ');
            push('day', day); lit(', '); push('year', year);
          } else { // short
            push('month', month + 1); lit('/');
            push('day', day); lit('/');
            push('year', pad(year % 100));
          }
        };
        const timePart = (style) => {
          const withSeconds = style === 'full' || style === 'long' ||
            style === 'medium' || o.second !== undefined;
          push('hour', hourStr()); lit(':');
          push('minute', pad(minute));
          if (withSeconds) { lit(':'); push('second', pad(second)); }
          if (hour12) { lit(' '); push('dayPeriod', dayPeriod()); }
          if (style === 'full' || style === 'long' || o.timeZoneName) {
            lit(' ');
            push('timeZoneName', utc ? 'UTC' : this._tzShort(date));
          }
        };
        if (o.dateStyle || o.timeStyle) {
          if (o.dateStyle) datePart(o.dateStyle);
          if (o.dateStyle && o.timeStyle) lit(' at ');
          if (o.timeStyle) timePart(o.timeStyle);
          return parts;
        }
        if (!this._hasFields) { datePart('short'); return parts; }
        let first = true;
        const sep = (s) => { if (!first) lit(s); first = false; };
        if (o.weekday) {
          sep(', ');
          push('weekday', o.weekday === 'long' ? DAYS[weekday]
            : o.weekday === 'narrow' ? DAYS[weekday][0] : DAYS_S[weekday]);
        }
        const hasDate = o.year || o.month || o.day;
        if (hasDate) {
          sep(', ');
          if (o.month === 'long' || o.month === 'short' || o.month === 'narrow') {
            push('month', monthStr(o.month));
            if (o.day) { lit(' '); push('day', o.day === '2-digit' ? pad(day) : day); }
            if (o.year) { lit(', '); push('year', o.year === '2-digit' ? pad(year % 100) : year); }
          } else {
            if (o.month) push('month', monthStr(o.month));
            if (o.day) { if (o.month) lit('/'); push('day', o.day === '2-digit' ? pad(day) : day); }
            if (o.year) { if (o.month || o.day) lit('/'); push('year', o.year === '2-digit' ? pad(year % 100) : year); }
          }
        }
        if (o.hour || o.minute || o.second) {
          sep(', ');
          push('hour', o.hour ? hourStr() : hourStr()); lit(':');
          push('minute', pad(minute));
          if (o.second) { lit(':'); push('second', pad(second)); }
          if (o.fractionalSecondDigits) {
            lit('.');
            push('fractionalSecond', String(date.getMilliseconds())
              .padStart(3, '0').slice(0, o.fractionalSecondDigits));
          }
          if (hour12) { lit(' '); push('dayPeriod', dayPeriod()); }
        }
        if (o.timeZoneName) {
          lit(' ');
          push('timeZoneName', utc ? 'UTC' : this._tzShort(date));
        }
        return parts;
      }
      _tzShort(date) {
        const off = -date.getTimezoneOffset();
        const sign = off < 0 ? '-' : '+';
        const a = Math.abs(off);
        return 'GMT' + sign + Math.floor(a / 60) +
          (a % 60 ? ':' + pad(a % 60) : '');
      }
      format(date) {
        const d = date === undefined ? new Date() : new Date(date);
        if (isNaN(d)) throw new RangeError('Invalid time value');
        return this._parts(d).map((p) => p.value).join('');
      }
      formatToParts(date) {
        const d = date === undefined ? new Date() : new Date(date);
        if (isNaN(d)) throw new RangeError('Invalid time value');
        return this._parts(d);
      }
      formatRange(start, end) {
        return this.format(start) + ' – ' + this.format(end);
      }
      formatRangeToParts(start, end) {
        return [
          ...this.formatToParts(start).map((p) => ({ ...p, source: 'startRange' })),
          { type: 'literal', value: ' – ', source: 'shared' },
          ...this.formatToParts(end).map((p) => ({ ...p, source: 'endRange' })),
        ];
      }
      static supportedLocalesOf(locales) {
        return supportedLocales(locales);
      }
    }
    // Avoid recursion in resolvedOptions default timeZone.
    DateTimeFormat.prototype._tzName = function () {
      const off = -new Date().getTimezoneOffset();
      return off === 0 ? 'UTC' : 'Etc/GMT' + (off > 0 ? '-' : '+') +
        Math.round(Math.abs(off) / 60);
    };

    const CURRENCIES = {
      USD: '$', EUR: '€', GBP: '£', JPY: '¥', CNY: '¥', INR: '₹',
      KRW: '₩', RUB: '₽', BRL: 'R$', CAD: '$', AUD: '$', CHF: 'CHF ',
      MXN: '$', ZAR: 'R', PLN: 'zł', SEK: 'kr', NOK: 'kr', DKK: 'kr',
      TRY: '₺', THB: '฿', VND: '₫', PHP: '₱', IDR: 'Rp', MYR: 'RM',
      SGD: '$', HKD: '$', NZD: '$', ILS: '₪', AED: 'د.إ', SAR: 'ر.س',
    };
    const ZERO_DECIMAL = new Set(['JPY','KRW','VND','CLP','ISK','HUF','TWD','UGX']);
    class NumberFormat {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        const o = options || {};
        this._o = o;
        if (o.style === 'currency' && !o.currency) {
          throw new TypeError('Currency code is required with currency style');
        }
        this.format = this.format.bind(this);
      }
      resolvedOptions() {
        const o = this._o;
        return {
          locale: this._locale, numberingSystem: 'latn',
          style: o.style || 'decimal',
          currency: o.currency, currencyDisplay: o.currencyDisplay || 'symbol',
          minimumIntegerDigits: o.minimumIntegerDigits || 1,
          minimumFractionDigits: o.minimumFractionDigits ??
            (o.style === 'currency' ? (ZERO_DECIMAL.has(o.currency) ? 0 : 2) : 0),
          maximumFractionDigits: o.maximumFractionDigits ??
            Math.max(o.minimumFractionDigits || 0,
              o.style === 'currency' ? (ZERO_DECIMAL.has(o.currency) ? 0 : 2)
              : o.notation === 'compact' ? 1 : 3),
          useGrouping: o.useGrouping !== false,
          notation: o.notation || 'standard',
          signDisplay: o.signDisplay || 'auto',
        };
      }
      _parts(value) {
        const o = this._o;
        const r = this.resolvedOptions();
        let n = Number(value);
        const parts = [];
        const push = (type, v) => parts.push({ type, value: String(v) });
        if (isNaN(n)) { push('nan', 'NaN'); return parts; }
        const negative = n < 0 || Object.is(n, -0);
        n = Math.abs(n);
        let suffix = '';
        if (o.style === 'percent') { n *= 100; suffix = '%'; }
        let compactSuffix = '';
        if (o.notation === 'compact' && isFinite(n)) {
          const units = [[1e12, 'T'], [1e9, 'B'], [1e6, 'M'], [1e3, 'K']];
          for (const [v, s] of units) {
            if (n >= v) { n /= v; compactSuffix = s; break; }
          }
        }
        if (o.notation === 'scientific' && isFinite(n) && n !== 0) {
          const exp = Math.floor(Math.log10(n));
          const mant = n / Math.pow(10, exp);
          if (negative) push('minusSign', '-');
          push('integer', mant.toFixed(r.maximumFractionDigits)
            .replace(/\.?0+$/, ''));
          push('exponentSeparator', 'E');
          if (exp < 0) push('exponentMinusSign', '-');
          push('exponentInteger', Math.abs(exp));
          return parts;
        }
        if (!isFinite(n)) {
          if (negative) push('minusSign', '-');
          push('infinity', '∞');
          return parts;
        }
        const minF = r.minimumFractionDigits, maxF = r.maximumFractionDigits;
        let fixed = n.toFixed(Math.min(maxF, 20));
        if (fixed.includes('.')) {
          const [i, f] = fixed.split('.');
          let frac = f.replace(/0+$/, '');
          while (frac.length < minF) frac += '0';
          fixed = frac ? i + '.' + frac : i;
        } else if (minF > 0) {
          fixed += '.' + '0'.repeat(minF);
        }
        let [int, frac] = fixed.split('.');
        int = int.padStart(r.minimumIntegerDigits, '0');
        const grouped = [];
        if (r.useGrouping && int.length > 3) {
          let rest = int;
          while (rest.length > 3) {
            grouped.unshift(rest.slice(-3));
            rest = rest.slice(0, -3);
          }
          grouped.unshift(rest);
        } else grouped.push(int);
        const sign = () => {
          if (negative && r.signDisplay !== 'never') push('minusSign', '-');
          else if (!negative && (r.signDisplay === 'always' ||
            r.signDisplay === 'exceptZero')) push('plusSign', '+');
        };
        if (o.style === 'currency') {
          const sym = o.currencyDisplay === 'code' ? o.currency + ' '
            : o.currencyDisplay === 'name' ? ''
            : (CURRENCIES[o.currency] || o.currency + ' ');
          if (o.currencySign === 'accounting' && negative) {
            push('literal', '('); push('currency', sym.trim());
          } else {
            sign(); push('currency', sym);
          }
        } else sign();
        grouped.forEach((g, i) => {
          if (i > 0) push('group', ',');
          push('integer', g);
        });
        if (frac) { push('decimal', '.'); push('fraction', frac); }
        if (compactSuffix) push('compact', compactSuffix);
        if (suffix) push('percentSign', suffix);
        if (o.style === 'currency' && o.currencyDisplay === 'name') {
          push('literal', ' '); push('currency', o.currency);
        }
        if (o.style === 'currency' && o.currencySign === 'accounting' && negative) {
          push('literal', ')');
        }
        if (o.style === 'unit' && o.unit) {
          push('literal', ' '); push('unit', o.unit.split('-').pop());
        }
        return parts;
      }
      format(value) {
        return this._parts(value).map((p) => p.value).join('');
      }
      formatToParts(value) { return this._parts(value); }
      formatRange(a, b) { return this.format(a) + '–' + this.format(b); }
      static supportedLocalesOf(locales) {
        return supportedLocales(locales);
      }
    }

    class PluralRules {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
      }
      select(n) {
        if (this._o.type === 'ordinal') {
          const v = Math.abs(Math.trunc(n)) % 100;
          if (v >= 11 && v <= 13) return 'other';
          switch (v % 10) {
            case 1: return 'one';
            case 2: return 'two';
            case 3: return 'few';
            default: return 'other';
          }
        }
        return n === 1 ? 'one' : 'other';
      }
      selectRange(a, b) { return this.select(b); }
      resolvedOptions() {
        return {
          locale: this._locale, type: this._o.type || 'cardinal',
          pluralCategories: this._o.type === 'ordinal'
            ? ['one', 'two', 'few', 'other'] : ['one', 'other'],
        };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    const RTF_UNITS = {
      second: ['second', 'seconds'], minute: ['minute', 'minutes'],
      hour: ['hour', 'hours'], day: ['day', 'days'],
      week: ['week', 'weeks'], month: ['month', 'months'],
      quarter: ['quarter', 'quarters'], year: ['year', 'years'],
    };
    class RelativeTimeFormat {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
        this.format = this.format.bind(this);
      }
      format(value, unit) {
        const u = String(unit).replace(/s$/, '');
        if (!RTF_UNITS[u]) throw new RangeError('Invalid unit: ' + unit);
        const n = Number(value);
        if (this._o.numeric === 'auto') {
          const special = {
            'day,-1': 'yesterday', 'day,0': 'today', 'day,1': 'tomorrow',
            'week,-1': 'last week', 'week,0': 'this week', 'week,1': 'next week',
            'month,-1': 'last month', 'month,0': 'this month', 'month,1': 'next month',
            'year,-1': 'last year', 'year,0': 'this year', 'year,1': 'next year',
            'hour,0': 'this hour', 'minute,0': 'this minute', 'second,0': 'now',
          };
          const hit = special[u + ',' + n];
          if (hit) return hit;
        }
        const word = Math.abs(n) === 1 ? RTF_UNITS[u][0] : RTF_UNITS[u][1];
        if (n === 0) return 'in 0 ' + word;
        return n < 0 ? Math.abs(n) + ' ' + word + ' ago'
          : 'in ' + n + ' ' + word;
      }
      formatToParts(value, unit) {
        return [{ type: 'literal', value: this.format(value, unit) }];
      }
      resolvedOptions() {
        return {
          locale: this._locale, style: this._o.style || 'long',
          numeric: this._o.numeric || 'always', numberingSystem: 'latn',
        };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    class ListFormat {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
        this.format = this.format.bind(this);
      }
      format(list) {
        const items = Array.from(list, String);
        if (items.length === 0) return '';
        if (items.length === 1) return items[0];
        const conj = this._o.type === 'disjunction' ? 'or'
          : this._o.type === 'unit' ? '' : 'and';
        if (items.length === 2) {
          return conj ? items[0] + ' ' + conj + ' ' + items[1]
            : items.join(', ');
        }
        const head = items.slice(0, -1).join(', ');
        return conj ? head + ', ' + conj + ' ' + items[items.length - 1]
          : items.join(', ');
      }
      formatToParts(list) {
        return [{ type: 'element', value: this.format(list) }];
      }
      resolvedOptions() {
        return {
          locale: this._locale, type: this._o.type || 'conjunction',
          style: this._o.style || 'long',
        };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    class Collator {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
        this.compare = this.compare.bind(this);
      }
      compare(a, b) {
        const sa = String(a), sb = String(b);
        if (this._o.numeric) {
          const na = parseFloat(sa), nb = parseFloat(sb);
          if (!isNaN(na) && !isNaN(nb) && na !== nb) return na < nb ? -1 : 1;
        }
        const x = this._o.sensitivity === 'case' ? sa : sa.toLowerCase();
        const y = this._o.sensitivity === 'case' ? sb : sb.toLowerCase();
        return x < y ? -1 : x > y ? 1 : 0;
      }
      resolvedOptions() {
        return {
          locale: this._locale, usage: this._o.usage || 'sort',
          sensitivity: this._o.sensitivity || 'variant',
          ignorePunctuation: !!this._o.ignorePunctuation,
          numeric: !!this._o.numeric, caseFirst: 'false',
        };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    class Segmenter {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
      }
      segment(input) {
        const str = String(input);
        const granularity = this._o.granularity || 'grapheme';
        const segs = [];
        if (granularity === 'grapheme') {
          // Code points + combining marks / ZWJ sequences /
          // regional-indicator pairs: close to UAX #29 for the
          // common cases.
          let cur = '', idx = 0;
          const cps = Array.from(str);
          let ri = 0;
          for (const cp of cps) {
            const code = cp.codePointAt(0);
            const joiner = /[\u0300-\u036f\ufe00-\ufe0f\u200d]/.test(cp) ||
              (code >= 0x1f3fb && code <= 0x1f3ff);
            const isRI = code >= 0x1f1e6 && code <= 0x1f1ff;
            if (cur && !joiner && !(isRI && ri % 2 === 1) &&
                !cur.endsWith('\u200d')) {
              segs.push({ segment: cur, index: idx, input: str });
              idx += cur.length; cur = cp; ri = isRI ? 1 : 0;
            } else {
              cur += cp; if (isRI) ri++;
            }
          }
          if (cur) segs.push({ segment: cur, index: idx, input: str });
        } else {
          const re = granularity === 'word'
            ? /[\p{L}\p{N}_]+(?:['’][\p{L}\p{N}_]+)?|\s+|[^\s\p{L}\p{N}_]/gu
            : /[^.!?]+[.!?]*\s*/g;
          let m;
          while ((m = re.exec(str)) !== null) {
            if (m[0] === '') break;
            const seg = { segment: m[0], index: m.index, input: str };
            if (granularity === 'word') {
              seg.isWordLike = /[\p{L}\p{N}]/u.test(m[0]);
            }
            segs.push(seg);
          }
        }
        return {
          [Symbol.iterator]() { return segs[Symbol.iterator](); },
          containing(i) {
            return segs.find((s) => i >= s.index &&
              i < s.index + s.segment.length);
          },
        };
      }
      resolvedOptions() {
        return { locale: this._locale, granularity: this._o.granularity || 'grapheme' };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    const DISPLAY = {
      language: {
        en: 'English', es: 'Spanish', fr: 'French', de: 'German',
        it: 'Italian', pt: 'Portuguese', ja: 'Japanese', ko: 'Korean',
        zh: 'Chinese', ru: 'Russian', ar: 'Arabic', hi: 'Hindi',
        nl: 'Dutch', pl: 'Polish', tr: 'Turkish', sv: 'Swedish',
        da: 'Danish', fi: 'Finnish', nb: 'Norwegian Bokmål',
        cs: 'Czech', uk: 'Ukrainian', he: 'Hebrew', th: 'Thai',
        vi: 'Vietnamese', id: 'Indonesian', ms: 'Malay',
      },
      region: {
        US: 'United States', GB: 'United Kingdom', DE: 'Germany',
        FR: 'France', ES: 'Spain', IT: 'Italy', JP: 'Japan',
        CN: 'China', KR: 'South Korea', IN: 'India', BR: 'Brazil',
        CA: 'Canada', AU: 'Australia', MX: 'Mexico', RU: 'Russia',
      },
      currency: {
        USD: 'US Dollar', EUR: 'Euro', GBP: 'British Pound',
        JPY: 'Japanese Yen', CNY: 'Chinese Yuan', INR: 'Indian Rupee',
      },
      script: { Latn: 'Latin', Cyrl: 'Cyrillic', Arab: 'Arabic', Hans: 'Simplified', Hant: 'Traditional' },
    };
    class DisplayNames {
      constructor(locales, options) {
        this._locale = resolveLocale(locales);
        this._o = options || {};
        if (!this._o.type) throw new TypeError('type is required');
      }
      of(code) {
        const table = DISPLAY[this._o.type] || {};
        const key = this._o.type === 'language'
          ? String(code).split('-')[0].toLowerCase() : String(code);
        if (table[key]) return table[key];
        if (this._o.fallback === 'none') return undefined;
        return String(code);
      }
      resolvedOptions() {
        return {
          locale: this._locale, style: this._o.style || 'long',
          type: this._o.type, fallback: this._o.fallback || 'code',
        };
      }
      static supportedLocalesOf(l) { return NumberFormat.supportedLocalesOf(l); }
    }

    G.Intl = {
      DateTimeFormat, NumberFormat, PluralRules, RelativeTimeFormat,
      ListFormat, Collator, Segmenter, DisplayNames,
      getCanonicalLocales(locales) {
        const list = Array.isArray(locales) ? locales : [locales];
        return list.filter(Boolean).map(canonical);
      },
      supportedValuesOf(key) {
        switch (key) {
          case 'calendar': return ['gregory'];
          case 'collation': return ['default'];
          case 'currency': return Object.keys(CURRENCIES);
          case 'numberingSystem': return ['latn'];
          case 'timeZone': return ['UTC'];
          case 'unit': return ['second', 'minute', 'hour', 'day',
            'week', 'month', 'year', 'percent', 'byte', 'kilobyte',
            'megabyte', 'gigabyte', 'celsius', 'fahrenheit', 'meter',
            'kilometer', 'mile', 'liter', 'gram', 'kilogram'];
          default: throw new RangeError('Invalid key: ' + key);
        }
      },
    };
    // Date/Number/String locale helpers route through Intl now.
    if (!Date.prototype.toLocaleDateString.__pluto178) {
      const orig = Date.prototype.toLocaleString;
      Date.prototype.toLocaleDateString = function (locales, options) {
        return new DateTimeFormat(locales, options).format(this);
      };
      Date.prototype.toLocaleTimeString = function (locales, options) {
        const o = options || (locales && typeof locales === 'object' &&
          !Array.isArray(locales) ? locales : undefined);
        return new DateTimeFormat(locales,
          o || { hour: 'numeric', minute: '2-digit', second: '2-digit' })
          .format(this);
      };
      Date.prototype.toLocaleString = function (locales, options) {
        const o = options || { dateStyle: 'short', timeStyle: 'medium' };
        // A bare locales argument with the old native behaviour
        // would ignore options; format with date+time fields.
        return new DateTimeFormat(locales, o).format(this);
      };
      Date.prototype.toLocaleDateString.__pluto178 = true;
      void orig;
    }
    Number.prototype.toLocaleString = function (locales, options) {
      return new NumberFormat(locales, options).format(this);
    };
    String.prototype.localeCompare = function (other, locales, options) {
      return new Collator(locales, options).compare(String(this), String(other));
    };
  }

  // ------------------------------------------------- AbortSignal
  if (typeof G.AbortSignal !== 'undefined') {
    const reasons = new WeakMap();
    const abortError = () => new DOMException(
      'signal is aborted without reason', 'AbortError');
    const signalTables = new WeakMap();
    const controllerSignals = new WeakMap();
    const controllerAborts = new WeakMap();
    const hostSignal = !('addEventListener' in AbortSignal.prototype);
    if (hostSignal && typeof G.EventTarget !== 'undefined') {
      try {
        Object.setPrototypeOf(AbortSignal.prototype, G.EventTarget.prototype);
      } catch (e) {}
    }
    if (!('reason' in AbortSignal.prototype)) {
      Object.defineProperty(AbortSignal.prototype, 'reason', {
        get() {
          if (!(this instanceof AbortSignal)) {
            throw new TypeError('called on a non-AbortSignal object');
          }
          if (!this.aborted) return undefined;
          return reasons.has(this) ? reasons.get(this) : abortError();
        },
        configurable: true, enumerable: true,
      });
    }
    const tableFor = (signal) => {
      if (!signalTables.has(signal)) {
        signalTables.set(signal, { entries: [], handler: null, seq: 0 });
      }
      return signalTables.get(signal);
    };
    const fireAbort = (signal, event, includeHandler) => {
      const t = tableFor(signal);
      const ev = event || new Event('abort');
      try { Object.defineProperty(ev, 'target', { value: signal }); } catch (e) {}
      try { Object.defineProperty(ev, 'currentTarget', { value: signal }); } catch (e) {}
      const entries = t.entries.slice();
      if (includeHandler && t.handler) entries.push(t.handler);
      entries.sort((a, b) => a.seq - b.seq);
      for (const e of entries) {
        try { e.fn.call(signal, ev); } catch (err) { G.reportError && G.reportError(err); }
        if (e.once) {
          const i = t.entries.indexOf(e);
          if (i >= 0) t.entries.splice(i, 1);
        }
      }
      return !ev.defaultPrevented;
    };
    if (hostSignal) {
      Object.defineProperties(AbortSignal.prototype, {
        addEventListener: { value: function (type, fn, opts) {
          if (!(this instanceof AbortSignal)) throw new TypeError('called on a non-AbortSignal object');
          if (typeof fn !== 'function' || String(type) !== 'abort') return;
          const t = tableFor(this);
          if (!t.entries.some((e) => e.fn === fn)) {
            t.entries.push({ fn, once: !!(opts && opts.once), seq: t.seq++ });
          }
        }, writable: true, configurable: true },
        removeEventListener: { value: function (type, fn) {
          if (!(this instanceof AbortSignal)) throw new TypeError('called on a non-AbortSignal object');
          const t = tableFor(this);
          const i = t.entries.findIndex((e) => e.fn === fn);
          if (i >= 0) t.entries.splice(i, 1);
        }, writable: true, configurable: true },
        dispatchEvent: { value: function (event) {
          if (!(this instanceof AbortSignal)) throw new TypeError('called on a non-AbortSignal object');
          if (!event || typeof event.type !== 'string') throw new TypeError('dispatchEvent: event required');
          if (event.type !== 'abort') return true;
          return fireAbort(this, event, true);
        }, writable: true, configurable: true },
        throwIfAborted: { value: function () {
          if (!(this instanceof AbortSignal)) throw new TypeError('called on a non-AbortSignal object');
          if (this.aborted) throw this.reason;
        }, writable: true, configurable: true },
      });
    }
    if (typeof G.AbortController !== 'undefined' &&
        !G.AbortController.__pluto178) {
      // The host installs `abort` as an own property per
      // instance, so patch instances via a constructor wrap.
      const OrigController = G.AbortController;
      const protoAbort = OrigController.prototype.abort;
      if (!('signal' in OrigController.prototype)) {
        Object.defineProperties(OrigController.prototype, {
          signal: { get() {
            if (!controllerSignals.has(this)) throw new TypeError('called on a non-AbortController object');
            return controllerSignals.get(this);
          }, configurable: true, enumerable: true },
          abort: { value: function (reason) {
            if (!controllerAborts.has(this)) throw new TypeError('called on a non-AbortController object');
            const signal = controllerSignals.get(this);
            const wasAborted = signal.aborted;
            if (!wasAborted) {
              reasons.set(signal, reason !== undefined ? reason : abortError());
            }
            const t = hostSignal ? tableFor(signal) : null;
            if (t) t.suppress = true;
            let out;
            try { out = controllerAborts.get(this)(reason); }
            finally { if (t) t.suppress = false; }
            if (!wasAborted && hostSignal) fireAbort(signal, null, true);
            return out;
          }, writable: true, configurable: true },
        });
      }
      const Wrapped = function AbortController() {
        if (!new.target) throw new TypeError('AbortController constructor requires new');
        const self = new OrigController();
        const signal = self.signal;
        const origAbort = Object.getOwnPropertyDescriptor(self, 'abort')
          ? self.abort.bind(self)
          : (reason) => protoAbort.call(self, reason);
        controllerSignals.set(self, signal);
        controllerAborts.set(self, origAbort);
        try { delete self.signal; } catch (e) {}
        try { delete self.abort; } catch (e) {}
        Object.setPrototypeOf(self, new.target.prototype || OrigController.prototype);
        if (hostSignal) {
          const t = tableFor(signal);
          let handler = null;
          Object.defineProperty(signal, 'onabort', {
            get: () => (t.suppress ? null : handler),
            set: (fn) => {
              handler = typeof fn === 'function' ? fn : null;
              t.handler = handler ? { fn: handler, once: false, seq: t.seq++ } : null;
            },
            configurable: true, enumerable: true,
          });
        }
        return self;
      };
      Wrapped.prototype = OrigController.prototype;
      Wrapped.__pluto178 = true;
      G.AbortController = Wrapped;
    }
    def(AbortSignal, 'abort', (...args) => {
      const c = new AbortController();
      c.abort(args[0]);
      return c.signal;
    });
    def(AbortSignal, 'timeout', (ms) => {
      const c = new AbortController();
      setTimeout(() => c.abort(new DOMException(
        'signal timed out', 'TimeoutError')), Math.max(0, Number(ms) || 0));
      return c.signal;
    });
    def(AbortSignal, 'any', (signals) => {
      const list = Array.from(signals);
      for (const s of list) {
        if (!(s instanceof AbortSignal)) {
          throw new TypeError('AbortSignal.any: argument is not an AbortSignal');
        }
      }
      const c = new AbortController();
      for (const s of list) {
        if (s.aborted) { c.abort(s.reason); return c.signal; }
      }
      for (const s of list) {
        s.addEventListener('abort', () => c.abort(s.reason), { once: true });
      }
      return c.signal;
    });
  }

  // ---------------------------------------------------------- URL
  if (typeof G.URL !== 'undefined') {
    def(URL, 'canParse', (url, base) => {
      try { new URL(url, base); return true; } catch (e) { return false; }
    });
    def(URL.prototype, 'toJSON', function () { return this.href; });
    def(URL, 'parse', (url, base) => {
      try { return new URL(url, base); } catch (e) { return null; }
    });
    // username/password: parse out of href; setters rebuild it.
    const authRe = /^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^/?#@]*)@/;
    defGet(URL.prototype, 'username', function () {
      const m = authRe.exec(this.href);
      if (!m) return '';
      return decodeURIComponent(m[2].split(':')[0] || '');
    }, function (v) {
      const m = authRe.exec(this.href);
      const pass = m && m[2].includes(':')
        ? ':' + m[2].split(':').slice(1).join(':') : '';
      const auth = v ? encodeURIComponent(v) + pass + '@' : (pass ? pass.slice(1) + '@' : '');
      this.href = m
        ? this.href.replace(authRe, '$1' + auth)
        : this.href.replace(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)/, '$1' + auth);
    });
    defGet(URL.prototype, 'password', function () {
      const m = authRe.exec(this.href);
      if (!m || !m[2].includes(':')) return '';
      return decodeURIComponent(m[2].split(':').slice(1).join(':'));
    }, function (v) {
      const m = authRe.exec(this.href);
      const user = m ? m[2].split(':')[0] : '';
      const auth = user + (v ? ':' + encodeURIComponent(v) : '') + '@';
      this.href = m
        ? this.href.replace(authRe, '$1' + auth)
        : this.href.replace(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)/, '$1' + auth);
    });
  }
  if (typeof G.URLSearchParams !== 'undefined') {
    defGet(URLSearchParams.prototype, 'size', function () {
      let n = 0;
      for (const _ of this.keys()) n++;
      return n;
    });
    def(URLSearchParams.prototype, 'sort', function () {
      const entries = Array.from(this.entries());
      entries.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0);
      const keys = Array.from(new Set(entries.map((e) => e[0])));
      for (const k of keys) this.delete(k);
      for (const [k, v] of entries) this.append(k, v);
    });
  }

  // ------------------------------------------------- fetch extras
  if (typeof G.Response !== 'undefined') {
    def(Response, 'json', (data, init) => {
      const headers = new Headers((init && init.headers) || {});
      if (!headers.has('content-type')) {
        headers.set('content-type', 'application/json');
      }
      return new Response(JSON.stringify(data),
        Object.assign({}, init, { headers }));
    });
    def(Response, 'redirect', (url, status) => {
      const code = status === undefined ? 302 : status;
      if (![301, 302, 303, 307, 308].includes(code)) {
        throw new RangeError('Invalid redirect status: ' + code);
      }
      return new Response(null, {
        status: code, headers: { Location: String(url) },
      });
    });
    def(Response, 'error', () => {
      const r = new Response(null);
      try { r.status = 0; } catch (e) {}
      try { r.type = 'error'; } catch (e) {}
      return r;
    });
  }
  if (typeof G.Request !== 'undefined') {
    def(Request.prototype, 'clone', function () {
      // Body bytes are not readable back from the host Request
      // object; clone carries url/method/headers/signal.
      return new Request(this.url, {
        method: this.method, headers: this.headers, signal: this.signal,
      });
    });
  }
  if (typeof G.Headers !== 'undefined') {
    def(Headers.prototype, 'getSetCookie', function () {
      const v = this.get('set-cookie');
      return v ? [v] : [];
    });
  }

  // -------------------------------------- ReadableStream source
  // The host constructor ignores an underlying source (fetch
  // bodies are fed from Rust). Wrap it: JS-constructed streams
  // get a real queue/pull/cancel implementation on objects
  // sharing the host prototype, so instanceof holds for both.
  if (typeof G.ReadableStream === 'undefined') {
    // Worker realms have no host stream; the wrap below then
    // provides the whole implementation on this prototype.
    G.ReadableStream = function ReadableStream() {};
  }
  if (!G.ReadableStream.__pluto178) {
    const OrigReadable = G.ReadableStream;
    const jsStreamState = new WeakMap();
    const hostGetReader = OrigReadable.prototype.getReader;
    const hostCancel = OrigReadable.prototype.cancel;
    const hostLocked = Object.getOwnPropertyDescriptor(
      OrigReadable.prototype, 'locked');
    const WrappedReadable = function ReadableStream(source, strategy) {
      const self = Object.create(OrigReadable.prototype);
      const queue = [];
      const waiters = [];
      const hwm = strategy && strategy.highWaterMark !== undefined
        ? Number(strategy.highWaterMark) : 1;
      const sizeFn = strategy && typeof strategy.size === 'function'
        ? strategy.size : () => 1;
      let queueSize = 0;
      let closed = false, errored = null, locked = false, pulling = false, pullAgain = false;
      const controller = {
        enqueue(chunk) {
          if (closed || errored) {
            throw new TypeError('ReadableStream is closed');
          }
          if (waiters.length) {
            waiters.shift().resolve({ value: chunk, done: false });
            pull();
          } else {
            queue.push(chunk);
            queueSize += Number(sizeFn(chunk)) || 0;
            if (hwm - queueSize > 0) pull();
          }
        },
        close() {
          if (closed) return;
          closed = true;
          while (waiters.length) waiters.shift().resolve({ value: undefined, done: true });
        },
        error(e) {
          if (closed || errored) return;
          errored = e;
          while (waiters.length) waiters.shift().reject(e);
        },
        get desiredSize() { return closed || errored ? null : hwm - queueSize; },
      };
      const pull = () => {
        if (!source || !source.pull || closed || errored) return;
        if (pulling) { pullAgain = true; return; }
        pulling = true;
        Promise.resolve()
          .then(() => source.pull(controller))
          .catch((e) => controller.error(e))
          .finally(() => {
            pulling = false;
            if (pullAgain) { pullAgain = false; pull(); }
          });
      };
      const getReaderImpl = (options) => {
        if (options && options.mode === 'byob') {
          throw new TypeError('BYOB readers are not supported');
        }
        if (locked) throw new TypeError('ReadableStream is locked');
        locked = true;
        let closedResolve, closedReject;
        const closedPromise = new Promise((res, rej) => {
          closedResolve = res; closedReject = rej;
        });
        closedPromise.catch(() => {});
        const reader = {
          get closed() { return closedPromise; },
          read() {
            if (queue.length) {
              const value = queue.shift();
              queueSize -= Number(sizeFn(value)) || 0;
              pull();
              return Promise.resolve({ value, done: false });
            }
            if (errored) return Promise.reject(errored);
            if (closed) return Promise.resolve({ value: undefined, done: true });
            pull();
            return new Promise((resolve, reject) => {
              waiters.push({
                resolve: (r) => { if (r.done) closedResolve(); resolve(r); },
                reject: (e) => { closedReject(e); reject(e); },
              });
            });
          },
          cancel(reason) {
            controller.close();
            closedResolve();
            return source && source.cancel
              ? Promise.resolve(source.cancel(reason)) : Promise.resolve();
          },
          releaseLock() { locked = false; },
        };
        if (typeof G.ReadableStreamDefaultReader !== 'undefined') {
          Object.setPrototypeOf(reader, G.ReadableStreamDefaultReader.prototype);
        }
        return reader;
      };
      const cancelImpl = (reason) => {
        controller.close();
        return source && source.cancel
          ? Promise.resolve(source.cancel(reason)) : Promise.resolve();
      };
      jsStreamState.set(self, {
        getReader: getReaderImpl,
        cancel: cancelImpl,
        get locked() { return locked; },
      });
      if (source && source.start) {
        Promise.resolve()
          .then(() => source.start(controller))
          .then(() => pull())
          .catch((e) => controller.error(e));
      } else {
        pull();
      }
      return self;
    };
    const defineStreamProto = (name, descriptor) => {
      try { Object.defineProperty(OrigReadable.prototype, name, descriptor); }
      catch (e) {}
    };
    defineStreamProto('getReader', { value: function (options) {
        const st = jsStreamState.get(this);
        if (st) return st.getReader(options);
        if (hostGetReader) return hostGetReader.call(this, options);
        throw new TypeError('getReader: not a ReadableStream');
      }, writable: true, configurable: true });
    defineStreamProto('cancel', { value: function (reason) {
        const st = jsStreamState.get(this);
        if (st) return st.cancel(reason);
        if (hostCancel) return hostCancel.call(this, reason);
        return Promise.resolve();
      }, writable: true, configurable: true });
    defineStreamProto('locked', { get: function () {
        const st = jsStreamState.get(this);
        if (st) return st.locked;
        if (hostLocked && hostLocked.get) return hostLocked.get.call(this);
        return false;
      }, configurable: true, enumerable: true });
    WrappedReadable.prototype = OrigReadable.prototype;
    WrappedReadable.__pluto178 = true;
    G.ReadableStream = WrappedReadable;
  }

  // ------------------------------------------------------- Streams
  // ReadableStream exists (fetch bodies). Writable/Transform
  // and the pipe/tee/from helpers are real queue plumbing.
  if (typeof G.ReadableStream !== 'undefined') {
    def(ReadableStream, 'from', (iterable) => {
      const it = iterable[Symbol.asyncIterator]
        ? iterable[Symbol.asyncIterator]()
        : iterable[Symbol.iterator]();
      return new ReadableStream({
        async pull(controller) {
          const { value, done } = await it.next();
          if (done) controller.close();
          else controller.enqueue(value);
        },
        cancel() { if (it.return) it.return(); },
      });
    });
    def(ReadableStream.prototype, 'tee', function () {
      const reader = this.getReader();
      const branches = [[], []];
      const waiters = [[], []];
      let done = false, error = null, reading = false;
      const pump = async () => {
        if (reading) return;
        reading = true;
        try {
          const { value, done: d } = await reader.read();
          if (d) { done = true; }
          else { branches[0].push(value); branches[1].push(value); }
        } catch (e) { error = e; done = true; }
        reading = false;
        for (const w of waiters.flat()) w();
        waiters[0].length = 0; waiters[1].length = 0;
      };
      const make = (i) => new ReadableStream({
        async pull(controller) {
          while (branches[i].length === 0 && !done) {
            pump();
            await new Promise((r) => waiters[i].push(r));
          }
          if (branches[i].length) controller.enqueue(branches[i].shift());
          else if (error) controller.error(error);
          else controller.close();
        },
      });
      return [make(0), make(1)];
    });
  }
  if (typeof G.WritableStream === 'undefined' &&
      typeof G.ReadableStream !== 'undefined') {
    class WritableStreamDefaultWriter {
      constructor(stream) {
        if (stream._writer) throw new TypeError('WritableStream is locked');
        stream._writer = this;
        this._stream = stream;
        this._closed = new Promise((res, rej) => {
          this._closeRes = res; this._closeRej = rej;
        });
        this._closed.catch(() => {});
        this._ready = stream._readyPromise || Promise.resolve();
      }
      get closed() { return this._closed; }
      get ready() { return this._ready; }
      get desiredSize() {
        const s = this._stream;
        return s._error || s._closed ? null : s._hwm - s._queueSize;
      }
      write(chunk) {
        const s = this._stream;
        if (s._error) return Promise.reject(s._error);
        if (s._closed) return Promise.reject(new TypeError('WritableStream is closed'));
        const size = Number(s._sizeFn(chunk)) || 0;
        s._queueSize += size;
        s._updateReady();
        const job = s._tail.then(async () => {
          try {
            if (s._sink.write) await s._sink.write(chunk, s._controller);
          } finally {
            s._queueSize -= size;
            s._updateReady();
          }
        });
        s._tail = job.catch(() => {});
        return job;
      }
      async close() {
        const s = this._stream;
        if (s._closed) return;
        s._closed = true;
        try {
          // RT2: close waits queued writes (spec); the sink
          // close used to overtake write jobs chained on
          // _tail, losing chunks (CompressionStream flush).
          await s._tail;
          if (s._sink.close) await s._sink.close(s._controller);
          this._closeRes();
        } catch (e) { s._error = e; this._closeRej(e); throw e; }
      }
      async abort(reason) {
        const s = this._stream;
        s._error = reason !== undefined ? reason
          : new DOMException('Aborted', 'AbortError');
        if (s._sink.abort) await s._sink.abort(s._error);
        this._closeRej(s._error);
      }
      releaseLock() {
        if (this._stream._writer === this) this._stream._writer = null;
      }
    }
    class WritableStream {
      constructor(sink, strategy) {
        this._sink = sink || {};
        this._writer = null;
        this._closed = false;
        this._error = null;
        this._hwm = strategy && strategy.highWaterMark !== undefined
          ? Number(strategy.highWaterMark) : 1;
        this._sizeFn = strategy && typeof strategy.size === 'function'
          ? strategy.size : () => 1;
        this._queueSize = 0;
        this._tail = Promise.resolve();
        this._readyRes = null;
        this._readyPromise = Promise.resolve();
        this._updateReady = () => {
          const desired = this._hwm - this._queueSize;
          if (desired <= 0 && !this._readyRes) {
            this._readyPromise = new Promise((res) => { this._readyRes = res; });
          } else if (desired > 0 && this._readyRes) {
            const res = this._readyRes;
            this._readyRes = null;
            res();
          }
          if (this._writer) this._writer._ready = this._readyPromise;
        };
        const self = this;
        this._controller = {
          error(e) { self._error = e; },
          signal: new AbortController().signal,
        };
        if (this._sink.start) {
          const r = this._sink.start(this._controller);
          if (r && r.catch) r.catch((e) => { this._error = e; });
        }
      }
      get locked() { return !!this._writer; }
      getWriter() { return new WritableStreamDefaultWriter(this); }
      async close() {
        const w = this.getWriter();
        try { await w.close(); } finally { w.releaseLock(); }
      }
      async abort(reason) {
        const w = this.getWriter();
        try { await w.abort(reason); } finally { w.releaseLock(); }
      }
    }
    G.WritableStream = WritableStream;
    G.WritableStreamDefaultWriter = WritableStreamDefaultWriter;
    G.WritableStreamDefaultController = illegal('WritableStreamDefaultController');
  }
  if (typeof G.TransformStream === 'undefined' &&
      typeof G.ReadableStream !== 'undefined') {
    class TransformStream {
      constructor(transformer) {
        const t = transformer || {};
        let controller;
        this.readable = new ReadableStream({
          start(c) { controller = c; },
        });
        const ctrl = {
          enqueue: (chunk) => controller.enqueue(chunk),
          error: (e) => controller.error(e),
          terminate: () => controller.close(),
          get desiredSize() { return 1; },
        };
        this._ctrl = ctrl;
        this.writable = new G.WritableStream({
          async write(chunk) {
            if (t.transform) await t.transform(chunk, ctrl);
            else controller.enqueue(chunk);
          },
          async close() {
            if (t.flush) await t.flush(ctrl);
            controller.close();
          },
          abort(reason) { controller.error(reason); },
        });
        if (t.start) {
          const r = t.start(ctrl);
          if (r && r.catch) r.catch((e) => controller.error(e));
        }
      }
    }
    G.TransformStream = TransformStream;
    G.TransformStreamDefaultController = illegal('TransformStreamDefaultController');
  }
  if (typeof G.ReadableStream !== 'undefined') {
    def(ReadableStream.prototype, 'pipeThrough', function (transform, options) {
      this.pipeTo(transform.writable, options).catch(() => {});
      return transform.readable;
    });
    def(ReadableStream.prototype, 'pipeTo', async function (dest, options) {
      const reader = this.getReader();
      const writer = dest.getWriter();
      const signal = options && options.signal;
      try {
        for (;;) {
          if (signal && signal.aborted) throw signal.reason;
          const { value, done } = await reader.read();
          if (done) break;
          await writer.write(value);
        }
        if (!options || !options.preventClose) await writer.close();
      } catch (e) {
        if (!options || !options.preventAbort) {
          try { await writer.abort(e); } catch (_) {}
        }
        if (!options || !options.preventCancel) {
          try { await reader.cancel(e); } catch (_) {}
        }
        throw e;
      } finally {
        reader.releaseLock();
        writer.releaseLock();
      }
    });
    def(ReadableStream.prototype, 'values', function () {
      const reader = this.getReader();
      return {
        async next() {
          const { value, done } = await reader.read();
          if (done) reader.releaseLock();
          return { value, done };
        },
        async return() {
          await reader.cancel();
          reader.releaseLock();
          return { done: true };
        },
        [Symbol.asyncIterator]() { return this; },
      };
    });
    if (!ReadableStream.prototype[Symbol.asyncIterator]) {
      ReadableStream.prototype[Symbol.asyncIterator] =
        ReadableStream.prototype.values;
    }
  }
  def(G, 'ByteLengthQueuingStrategy', class ByteLengthQueuingStrategy {
    constructor(init) { this.highWaterMark = init && init.highWaterMark; }
    size(chunk) { return chunk.byteLength || 0; }
  });
  def(G, 'CountQueuingStrategy', class CountQueuingStrategy {
    constructor(init) { this.highWaterMark = init && init.highWaterMark; }
    size() { return 1; }
  });
  if (typeof G.TextEncoderStream === 'undefined' &&
      typeof G.TransformStream !== 'undefined') {
    G.TextEncoderStream = class TextEncoderStream extends G.TransformStream {
      constructor() {
        const enc = new TextEncoder();
        super({ transform(chunk, c) { c.enqueue(enc.encode(String(chunk))); } });
        this.encoding = 'utf-8';
      }
    };
    G.TextDecoderStream = class TextDecoderStream extends G.TransformStream {
      constructor(label, options) {
        const dec = new TextDecoder(label, options);
        super({
          transform(chunk, c) {
            const s = dec.decode(chunk, { stream: true });
            if (s) c.enqueue(s);
          },
          flush(c) {
            const s = dec.decode();
            if (s) c.enqueue(s);
          },
        });
        this.encoding = dec.encoding;
        this.fatal = dec.fatal;
        this.ignoreBOM = dec.ignoreBOM;
      }
    };
  }

  // ------------------------------------------- MessageChannel etc
  if (typeof G.MessageChannel === 'undefined') {
    class MessagePort {
      constructor() {
        this._other = null;
        this._queue = [];
        this._started = false;
        this._closed = false;
        this.onmessage = null;
        this.onmessageerror = null;
        this._lt = wireListeners(this, ['message', 'messageerror']);
        // wireListeners replaced dispatchEvent; keep onmessage
        // in sync: starting happens when onmessage is set.
        let handler = null;
        Object.defineProperty(this, 'onmessage', {
          get: () => handler,
          set: (fn) => { handler = fn; if (fn) this.start(); },
          configurable: true, enumerable: true,
        });
        this._getHandler = () => handler;
      }
      postMessage(message, transferOrOptions) {
        if (this._closed || !this._other) return;
        const transfer = Array.isArray(transferOrOptions)
          ? transferOrOptions
          : (transferOrOptions && transferOrOptions.transfer) || [];
        let data;
        try {
          data = structuredClone(message, { transfer });
        } catch (e) {
          // Transfer unsupported by the host clone: fall back to
          // a plain clone (sender keeps its buffer — stated).
          data = structuredClone(message);
        }
        const other = this._other;
        queueMicrotask(() => other._deliver(data));
      }
      _deliver(data) {
        if (this._closed) return;
        if (!this._started) { this._queue.push(data); return; }
        const ev = new MessageEvent('message', { data });
        this._lt.fire('message', ev);
      }
      start() {
        if (this._started) return;
        this._started = true;
        const q = this._queue.splice(0);
        for (const data of q) queueMicrotask(() => this._deliver(data));
      }
      close() { this._closed = true; this._queue.length = 0; }
    }
    class MessageChannel {
      constructor() {
        this.port1 = new MessagePort();
        this.port2 = new MessagePort();
        this.port1._other = this.port2;
        this.port2._other = this.port1;
      }
    }
    G.MessagePort = MessagePort;
    G.MessageChannel = MessageChannel;
  }
  if (typeof G.BroadcastChannel === 'undefined') {
    // Record 182: cross-context delivery through the host
    // bus (`__pluto_bc_post`, installed by bindings/broadcast.rs
    // in page/worker/SW realms). The bus fans out to every
    // same-origin realm — other tabs via the shell, workers
    // and service workers in-process — and each realm's task
    // loop calls `__pluto_bc_deliver`, so delivery is a task,
    // never a microtask, and the sender object is skipped.
    // Without the host hook (bare test realms) delivery stays
    // same-realm, still async via a timer task.
    const channels = new Map();
    let nextObjectId = 1;
    const deliverLocal = (name, data, origin, ownEndpoint, sourceObject, isError) => {
      const peers = channels.get(name) || new Set();
      for (const peer of Array.from(peers)) {
        if (peer._closed) continue;
        if (ownEndpoint && peer._objectId === sourceObject) continue;
        const type = isError ? 'messageerror' : 'message';
        const ev = new MessageEvent(type, { data, origin });
        peer._lt.fire(type, ev);
      }
    };
    G.__pluto_bc_deliver = deliverLocal;
    class BroadcastChannel {
      constructor(name) {
        this.name = String(name);
        this.onmessage = null;
        this.onmessageerror = null;
        this._closed = false;
        this._objectId = nextObjectId++;
        this._lt = wireListeners(this, ['message', 'messageerror']);
        if (!channels.has(this.name)) channels.set(this.name, new Set());
        channels.get(this.name).add(this);
      }
      postMessage(message) {
        if (this._closed) {
          throw new DOMException('BroadcastChannel is closed', 'InvalidStateError');
        }
        // Clone first: DataCloneError for functions/symbols/
        // cycles, and later mutation cannot leak to receivers.
        const data = structuredClone(message);
        if (typeof G.__pluto_bc_post === 'function') {
          G.__pluto_bc_post(this.name, data, this._objectId);
        } else {
          const origin = G.location ? G.location.origin : '';
          const name = this.name;
          const objectId = this._objectId;
          setTimeout(() => deliverLocal(name, data, origin, true, objectId, false), 0);
        }
      }
      close() {
        this._closed = true;
        const set = channels.get(this.name);
        if (set) set.delete(this);
      }
    }
    G.BroadcastChannel = BroadcastChannel;
  }

  // ------------------------------------------------ File/FileReader
  if (typeof G.File === 'undefined' && typeof G.Blob !== 'undefined') {
    const fileMeta = new WeakMap();
    class File extends G.Blob {
      constructor(bits, name, options) {
        if (name === undefined) throw new TypeError('File constructor: name is required');
        super(bits, options);
        Object.setPrototypeOf(this, new.target.prototype);
        fileMeta.set(this, {
          name: String(name),
          lastModified: options && options.lastModified !== undefined
            ? Number(options.lastModified) : Date.now(),
        });
      }
      get name() {
        const m = fileMeta.get(this);
        if (!m) throw new TypeError('called on a non-File object');
        return m.name;
      }
      get lastModified() {
        const m = fileMeta.get(this);
        if (!m) throw new TypeError('called on a non-File object');
        return m.lastModified;
      }
      get webkitRelativePath() {
        if (!fileMeta.has(this)) throw new TypeError('called on a non-File object');
        return '';
      }
    }
    G.File = File;
  }
  if (typeof G.FileReader === 'undefined') {
    const readerState = new WeakMap();
    class FileReader {
      constructor() {
        readerState.set(this, { readyState: 0, result: null, error: null });
        this._lt = wireListeners(this,
          ['load', 'error', 'loadstart', 'loadend', 'progress', 'abort'], true);
        this._aborted = false;
      }
      get readyState() { return readerState.get(this).readyState; }
      get result() { return readerState.get(this).result; }
      get error() { return readerState.get(this).error; }
      _read(blob, mode, encoding) {
        if (typeof G.Blob === 'undefined' || !(blob instanceof G.Blob)) {
          throw new TypeError('FileReader: argument must be a Blob');
        }
        if (readerState.get(this).readyState === 1) {
          throw new DOMException('FileReader is busy', 'InvalidStateError');
        }
        readerState.get(this).readyState = 1;
        this._aborted = false;
        this._lt.fire('loadstart', new Event('loadstart'));
        const done = (result) => {
          if (this._aborted) return;
          readerState.get(this).readyState = 2;
          readerState.get(this).result = result;
          this._lt.fire('load', new Event('load'));
          this._lt.fire('loadend', new Event('loadend'));
        };
        const fail = (e) => {
          if (this._aborted) return;
          readerState.get(this).readyState = 2;
          readerState.get(this).error = e;
          this._lt.fire('error', new Event('error'));
          this._lt.fire('loadend', new Event('loadend'));
        };
        blob.arrayBuffer().then((buf) => {
          const progress = new Event('progress');
          progress.loaded = buf.byteLength;
          progress.total = buf.byteLength;
          progress.lengthComputable = true;
          this._lt.fire('progress', progress);
          if (mode === 'arrayBuffer') done(buf);
          else if (mode === 'text') {
            let dec;
            try { dec = new TextDecoder(encoding || 'utf-8'); }
            catch (e) { dec = new TextDecoder(); }
            done(dec.decode(buf));
          }
          else if (mode === 'binary') {
            const bytes = new Uint8Array(buf);
            let s = '';
            for (let i = 0; i < bytes.length; i += 8192) {
              s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
            }
            done(s);
          } else { // dataURL
            const bytes = new Uint8Array(buf);
            let s = '';
            for (let i = 0; i < bytes.length; i += 8192) {
              s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
            }
            done('data:' + (blob.type || 'application/octet-stream') +
              ';base64,' + btoa(s));
          }
        }, fail);
      }
      readAsArrayBuffer(blob) { this._read(blob, 'arrayBuffer'); }
      readAsText(blob, encoding) { this._read(blob, 'text', encoding); }
      readAsDataURL(blob) { this._read(blob, 'dataURL'); }
      readAsBinaryString(blob) { this._read(blob, 'binary'); }
      abort() {
        if (readerState.get(this).readyState !== 1) return;
        this._aborted = true;
        readerState.get(this).readyState = 2;
        readerState.get(this).result = null;
        this._lt.fire('abort', new Event('abort'));
        this._lt.fire('loadend', new Event('loadend'));
      }
    }
    FileReader.EMPTY = 0; FileReader.LOADING = 1; FileReader.DONE = 2;
    if (typeof G.EventTarget !== 'undefined') {
      Object.setPrototypeOf(FileReader.prototype, G.EventTarget.prototype);
    }
    FileReader.prototype.EMPTY = 0;
    FileReader.prototype.LOADING = 1;
    FileReader.prototype.DONE = 2;
    G.FileReader = FileReader;
  }
  if (typeof G.Blob !== 'undefined') {
    def(Blob.prototype, 'stream', function () {
      const blob = this;
      return new ReadableStream({
        async start(controller) {
          controller.enqueue(new Uint8Array(await blob.arrayBuffer()));
          controller.close();
        },
      });
    });
  }

  // DOMParser / XMLSerializer / XMLDocument / XPath: the
  // shared xml_family.js, installed right after this shim
  // (api178.rs) and verbatim in tok-js as prelude part 13.

  // --------------------------------------------- DOM geometry
  if (typeof G.DOMRect === 'undefined') {
    class DOMRectReadOnly {
      constructor(x, y, width, height) {
        this.x = Number(x) || 0; this.y = Number(y) || 0;
        this.width = Number(width) || 0; this.height = Number(height) || 0;
      }
      get left() { return Math.min(this.x, this.x + this.width); }
      get right() { return Math.max(this.x, this.x + this.width); }
      get top() { return Math.min(this.y, this.y + this.height); }
      get bottom() { return Math.max(this.y, this.y + this.height); }
      toJSON() {
        return { x: this.x, y: this.y, width: this.width, height: this.height,
          top: this.top, right: this.right, bottom: this.bottom, left: this.left };
      }
      static fromRect(other) {
        return new DOMRectReadOnly(other.x, other.y, other.width, other.height);
      }
    }
    class DOMRect extends DOMRectReadOnly {
      static fromRect(other) {
        return new DOMRect(other.x, other.y, other.width, other.height);
      }
    }
    G.DOMRectReadOnly = DOMRectReadOnly;
    G.DOMRect = DOMRect;
  }
  if (typeof G.DOMPoint === 'undefined') {
    class DOMPointReadOnly {
      constructor(x, y, z, w) {
        this.x = Number(x) || 0; this.y = Number(y) || 0;
        this.z = Number(z) || 0; this.w = w === undefined ? 1 : Number(w);
      }
      matrixTransform(matrix) {
        const m = matrix instanceof G.DOMMatrix ? matrix : new G.DOMMatrix(matrix);
        return new DOMPoint(
          m.m11 * this.x + m.m21 * this.y + m.m31 * this.z + m.m41 * this.w,
          m.m12 * this.x + m.m22 * this.y + m.m32 * this.z + m.m42 * this.w,
          m.m13 * this.x + m.m23 * this.y + m.m33 * this.z + m.m43 * this.w,
          m.m14 * this.x + m.m24 * this.y + m.m34 * this.z + m.m44 * this.w);
      }
      toJSON() { return { x: this.x, y: this.y, z: this.z, w: this.w }; }
      static fromPoint(p) { return new DOMPointReadOnly(p.x, p.y, p.z, p.w); }
    }
    class DOMPoint extends DOMPointReadOnly {
      static fromPoint(p) { return new DOMPoint(p.x, p.y, p.z, p.w); }
    }
    G.DOMPointReadOnly = DOMPointReadOnly;
    G.DOMPoint = DOMPoint;
  }
  if (typeof G.DOMMatrix === 'undefined') {
    class DOMMatrixReadOnly {
      constructor(init) {
        // Column-major m11..m44; a=m11 b=m12 c=m21 d=m22 e=m41 f=m42.
        this.m11 = 1; this.m12 = 0; this.m13 = 0; this.m14 = 0;
        this.m21 = 0; this.m22 = 1; this.m23 = 0; this.m24 = 0;
        this.m31 = 0; this.m32 = 0; this.m33 = 1; this.m34 = 0;
        this.m41 = 0; this.m42 = 0; this.m43 = 0; this.m44 = 1;
        if (Array.isArray(init) || ArrayBuffer.isView(init)) {
          const v = Array.from(init);
          if (v.length === 6) {
            [this.m11, this.m12, this.m21, this.m22, this.m41, this.m42] = v;
          } else if (v.length === 16) {
            const names = ['m11','m12','m13','m14','m21','m22','m23','m24',
              'm31','m32','m33','m34','m41','m42','m43','m44'];
            names.forEach((n, i) => { this[n] = v[i]; });
          } else throw new TypeError('DOMMatrix: sequence must have 6 or 16 items');
        } else if (typeof init === 'string' && init.trim()) {
          const m = /matrix\(([^)]+)\)/.exec(init);
          const m3 = /matrix3d\(([^)]+)\)/.exec(init);
          if (m) {
            const v = m[1].split(',').map(Number);
            [this.m11, this.m12, this.m21, this.m22, this.m41, this.m42] = v;
          } else if (m3) {
            const v = m3[1].split(',').map(Number);
            const names = ['m11','m12','m13','m14','m21','m22','m23','m24',
              'm31','m32','m33','m34','m41','m42','m43','m44'];
            names.forEach((n, i) => { this[n] = v[i]; });
          } else if (init.trim() !== 'none') {
            // Record 181: a CSS transform function list
            // (`translate3d(…) rotateX(…)`), composed in spec
            // order (leftmost outermost). Lengths are px (or
            // unitless); angles deg/rad/turn.
            const parsed = DOMMatrixReadOnly._parseTransformList(init);
            if (!parsed) {
              throw new DOMException('Failed to parse transform', 'SyntaxError');
            }
            Object.assign(this, parsed);
          }
        } else if (init && typeof init === 'object') {
          for (const n of ['m11','m12','m13','m14','m21','m22','m23','m24',
            'm31','m32','m33','m34','m41','m42','m43','m44']) {
            if (init[n] !== undefined) this[n] = Number(init[n]);
          }
          if (init.a !== undefined) this.m11 = init.a;
          if (init.b !== undefined) this.m12 = init.b;
          if (init.c !== undefined) this.m21 = init.c;
          if (init.d !== undefined) this.m22 = init.d;
          if (init.e !== undefined) this.m41 = init.e;
          if (init.f !== undefined) this.m42 = init.f;
        }
      }
      get a() { return this.m11; } get b() { return this.m12; }
      get c() { return this.m21; } get d() { return this.m22; }
      get e() { return this.m41; } get f() { return this.m42; }
      get is2D() {
        return this.m13 === 0 && this.m14 === 0 && this.m23 === 0 &&
          this.m24 === 0 && this.m31 === 0 && this.m32 === 0 &&
          this.m33 === 1 && this.m34 === 0 && this.m43 === 0 && this.m44 === 1;
      }
      get isIdentity() {
        return this.m11 === 1 && this.m22 === 1 && this.m33 === 1 &&
          this.m44 === 1 && this.m12 === 0 && this.m21 === 0 &&
          this.m41 === 0 && this.m42 === 0 && this.is2D;
      }
      _mul(o) {
        const A = this, B = o;
        const out = new DOMMatrix();
        const get = (m, r, c) => m['m' + r + c];
        for (let r = 1; r <= 4; r++) {
          for (let c = 1; c <= 4; c++) {
            let sum = 0;
            for (let k = 1; k <= 4; k++) sum += get(A, k, c) * get(B, r, k);
            out['m' + r + c] = sum;
          }
        }
        return out;
      }
      multiply(other) { return this._mul(new DOMMatrix(other)); }
      translate(tx, ty, tz) {
        const m = new DOMMatrix();
        m.m41 = Number(tx) || 0; m.m42 = Number(ty) || 0; m.m43 = Number(tz) || 0;
        return this._mul(m);
      }
      scale(sx, sy, sz) {
        const m = new DOMMatrix();
        m.m11 = Number(sx); m.m22 = sy === undefined ? Number(sx) : Number(sy);
        m.m33 = sz === undefined ? 1 : Number(sz);
        return this._mul(m);
      }
      rotate(rx, ry, rz) {
        // One argument rotates about Z (the historical form);
        // three rotate about X, then Y, then Z (post-multiplied
        // in that order, per Geometry Interfaces).
        if (ry === undefined && rz === undefined) {
          return this.rotateAxisAngle(0, 0, 1, Number(rx) || 0);
        }
        return this.rotateAxisAngle(1, 0, 0, Number(rx) || 0)
          .rotateAxisAngle(0, 1, 0, Number(ry) || 0)
          .rotateAxisAngle(0, 0, 1, Number(rz) || 0);
      }
      rotateAxisAngle(x, y, z, deg) {
        let ax = Number(x) || 0, ay = Number(y) || 0, az = Number(z) || 0;
        const len = Math.hypot(ax, ay, az);
        if (len === 0) return this._mul(new DOMMatrix());
        ax /= len; ay /= len; az /= len;
        const rad = (Number(deg) || 0) * Math.PI / 180;
        const c = Math.cos(rad), sn = Math.sin(rad), t = 1 - c;
        const m = new DOMMatrix();
        // Column-major m<col><row>: column 1 is the x-axis image.
        m.m11 = t * ax * ax + c; m.m12 = t * ax * ay + sn * az;
        m.m13 = t * ax * az - sn * ay;
        m.m21 = t * ax * ay - sn * az; m.m22 = t * ay * ay + c;
        m.m23 = t * ay * az + sn * ax;
        m.m31 = t * ax * az + sn * ay; m.m32 = t * ay * az - sn * ax;
        m.m33 = t * az * az + c;
        return this._mul(m);
      }
      rotateFromVector(x, y) {
        return this.rotateAxisAngle(0, 0, 1,
          Math.atan2(Number(y) || 0, Number(x) || 0) * 180 / Math.PI);
      }
      scale3d(scale, originX, originY, originZ) {
        const s = Number(scale);
        const ox = Number(originX) || 0, oy = Number(originY) || 0;
        const oz = Number(originZ) || 0;
        return this.translate(ox, oy, oz)
          ._mul((() => { const m = new DOMMatrix();
            m.m11 = s; m.m22 = s; m.m33 = s; return m; })())
          .translate(-ox, -oy, -oz);
      }
      skewX(deg) {
        const m = new DOMMatrix();
        m.m21 = Math.tan((Number(deg) || 0) * Math.PI / 180);
        return this._mul(m);
      }
      skewY(deg) {
        const m = new DOMMatrix();
        m.m12 = Math.tan((Number(deg) || 0) * Math.PI / 180);
        return this._mul(m);
      }
      flipX() { const m = new DOMMatrix(); m.m11 = -1; return this._mul(m); }
      flipY() { const m = new DOMMatrix(); m.m22 = -1; return this._mul(m); }
      inverse() {
        // 2D fast path + general adjugate for 4x4.
        const a = this;
        if (a.is2D) {
          const det = a.m11 * a.m22 - a.m12 * a.m21;
          if (det === 0) return new DOMMatrix([NaN, NaN, NaN, NaN, NaN, NaN]);
          const out = new DOMMatrix();
          out.m11 = a.m22 / det; out.m12 = -a.m12 / det;
          out.m21 = -a.m21 / det; out.m22 = a.m11 / det;
          out.m41 = (a.m21 * a.m42 - a.m22 * a.m41) / det;
          out.m42 = (a.m12 * a.m41 - a.m11 * a.m42) / det;
          return out;
        }
        const m = [];
        for (let c = 1; c <= 4; c++) for (let r = 1; r <= 4; r++) m.push(a['m' + c + r]);
        // m is column-major flat; use standard inverse routine.
        const inv = new Array(16);
        inv[0] = m[5]*m[10]*m[15] - m[5]*m[11]*m[14] - m[9]*m[6]*m[15] + m[9]*m[7]*m[14] + m[13]*m[6]*m[11] - m[13]*m[7]*m[10];
        inv[4] = -m[4]*m[10]*m[15] + m[4]*m[11]*m[14] + m[8]*m[6]*m[15] - m[8]*m[7]*m[14] - m[12]*m[6]*m[11] + m[12]*m[7]*m[10];
        inv[8] = m[4]*m[9]*m[15] - m[4]*m[11]*m[13] - m[8]*m[5]*m[15] + m[8]*m[7]*m[13] + m[12]*m[5]*m[11] - m[12]*m[7]*m[9];
        inv[12] = -m[4]*m[9]*m[14] + m[4]*m[10]*m[13] + m[8]*m[5]*m[14] - m[8]*m[6]*m[13] - m[12]*m[5]*m[10] + m[12]*m[6]*m[9];
        inv[1] = -m[1]*m[10]*m[15] + m[1]*m[11]*m[14] + m[9]*m[2]*m[15] - m[9]*m[3]*m[14] - m[13]*m[2]*m[11] + m[13]*m[3]*m[10];
        inv[5] = m[0]*m[10]*m[15] - m[0]*m[11]*m[14] - m[8]*m[2]*m[15] + m[8]*m[3]*m[14] + m[12]*m[2]*m[11] - m[12]*m[3]*m[10];
        inv[9] = -m[0]*m[9]*m[15] + m[0]*m[11]*m[13] + m[8]*m[1]*m[15] - m[8]*m[3]*m[13] - m[12]*m[1]*m[11] + m[12]*m[3]*m[9];
        inv[13] = m[0]*m[9]*m[14] - m[0]*m[10]*m[13] - m[8]*m[1]*m[14] + m[8]*m[2]*m[13] + m[12]*m[1]*m[10] - m[12]*m[2]*m[9];
        inv[2] = m[1]*m[6]*m[15] - m[1]*m[7]*m[14] - m[5]*m[2]*m[15] + m[5]*m[3]*m[14] + m[13]*m[2]*m[7] - m[13]*m[3]*m[6];
        inv[6] = -m[0]*m[6]*m[15] + m[0]*m[7]*m[14] + m[4]*m[2]*m[15] - m[4]*m[3]*m[14] - m[12]*m[2]*m[7] + m[12]*m[3]*m[6];
        inv[10] = m[0]*m[5]*m[15] - m[0]*m[7]*m[13] - m[4]*m[1]*m[15] + m[4]*m[3]*m[13] + m[12]*m[1]*m[7] - m[12]*m[3]*m[5];
        inv[14] = -m[0]*m[5]*m[14] + m[0]*m[6]*m[13] + m[4]*m[1]*m[14] - m[4]*m[2]*m[13] - m[12]*m[1]*m[6] + m[12]*m[2]*m[5];
        inv[3] = -m[1]*m[6]*m[11] + m[1]*m[7]*m[10] + m[5]*m[2]*m[11] - m[5]*m[3]*m[10] - m[9]*m[2]*m[7] + m[9]*m[3]*m[6];
        inv[7] = m[0]*m[6]*m[11] - m[0]*m[7]*m[10] - m[4]*m[2]*m[11] + m[4]*m[3]*m[10] + m[8]*m[2]*m[7] - m[8]*m[3]*m[6];
        inv[11] = -m[0]*m[5]*m[11] + m[0]*m[7]*m[9] + m[4]*m[1]*m[11] - m[4]*m[3]*m[9] - m[8]*m[1]*m[7] + m[8]*m[3]*m[5];
        inv[15] = m[0]*m[5]*m[10] - m[0]*m[6]*m[9] - m[4]*m[1]*m[10] + m[4]*m[2]*m[9] + m[8]*m[1]*m[6] - m[8]*m[2]*m[5];
        let det = m[0]*inv[0] + m[1]*inv[4] + m[2]*inv[8] + m[3]*inv[12];
        if (det === 0) return new DOMMatrix(new Array(16).fill(NaN));
        det = 1 / det;
        return new DOMMatrix(inv.map((v) => v * det));
      }
      transformPoint(p) {
        return new G.DOMPoint(p.x, p.y, p.z || 0, p.w === undefined ? 1 : p.w)
          .matrixTransform(this);
      }
      toFloat32Array() { return new Float32Array(this._flat()); }
      toFloat64Array() { return new Float64Array(this._flat()); }
      _flat() {
        const out = [];
        for (let c = 1; c <= 4; c++) for (let r = 1; r <= 4; r++) out.push(this['m' + c + r]);
        return out;
      }
      toString() {
        if (this.is2D) {
          return 'matrix(' + [this.m11, this.m12, this.m21, this.m22,
            this.m41, this.m42].join(', ') + ')';
        }
        return 'matrix3d(' + this._flat().join(', ') + ')';
      }
      toJSON() { return { a: this.a, b: this.b, c: this.c, d: this.d, e: this.e, f: this.f }; }
      static _parseTransformList(str) {
        const re = /([a-zA-Z][a-zA-Z0-9]*)\(([^)]*)\)/g;
        let out = new DOMMatrix();
        let seen = false;
        let consumed = '';
        let match;
        const num = (tok) => {
          const v = parseFloat(tok);
          return Number.isFinite(v) ? v : null;
        };
        const ang = (tok) => {
          const v = parseFloat(tok);
          if (!Number.isFinite(v)) return null;
          if (/rad$/.test(tok.trim())) return v * 180 / Math.PI;
          if (/turn$/.test(tok.trim())) return v * 360;
          if (/grad$/.test(tok.trim())) return v * 0.9;
          return v;
        };
        while ((match = re.exec(str)) !== null) {
          seen = true;
          consumed += match[0];
          const name = match[1].toLowerCase();
          const args = match[2].split(/[\s,]+/).filter(Boolean);
          const nums = args.map(num);
          if (nums.some((v) => v === null)) return null;
          switch (name) {
            case 'translate':
              out = out.translate(nums[0], nums[1] || 0); break;
            case 'translatex': out = out.translate(nums[0], 0); break;
            case 'translatey': out = out.translate(0, nums[0]); break;
            case 'translatez': out = out.translate(0, 0, nums[0]); break;
            case 'translate3d':
              out = out.translate(nums[0], nums[1] || 0, nums[2] || 0); break;
            case 'scale':
              out = out.scale(nums[0], nums.length > 1 ? nums[1] : nums[0]); break;
            case 'scalex': out = out.scale(nums[0], 1); break;
            case 'scaley': out = out.scale(1, nums[0]); break;
            case 'scalez': out = out.scale(1, 1, nums[0]); break;
            case 'scale3d':
              out = out.scale(nums[0], nums[1], nums[2]); break;
            case 'rotate': case 'rotatez': {
              const a = ang(args[0]); if (a === null) return null;
              out = out.rotateAxisAngle(0, 0, 1, a); break;
            }
            case 'rotatex': {
              const a = ang(args[0]); if (a === null) return null;
              out = out.rotateAxisAngle(1, 0, 0, a); break;
            }
            case 'rotatey': {
              const a = ang(args[0]); if (a === null) return null;
              out = out.rotateAxisAngle(0, 1, 0, a); break;
            }
            case 'rotate3d': {
              const a = ang(args[3]); if (a === null) return null;
              out = out.rotateAxisAngle(nums[0], nums[1], nums[2], a); break;
            }
            case 'skewx': {
              const a = ang(args[0]); if (a === null) return null;
              out = out.skewX(a); break;
            }
            case 'skewy': {
              const a = ang(args[0]); if (a === null) return null;
              out = out.skewY(a); break;
            }
            case 'perspective': {
              if (!(nums[0] > 0)) return null;
              const m = new DOMMatrix();
              m.m34 = -1 / nums[0];
              out = out._mul(m); break;
            }
            case 'matrix':
              if (nums.length !== 6) return null;
              out = out._mul(new DOMMatrix(nums)); break;
            case 'matrix3d':
              if (nums.length !== 16) return null;
              out = out._mul(new DOMMatrix(nums)); break;
            default: return null;
          }
        }
        if (!seen) return null;
        // Reject trailing garbage the regex skipped.
        if (str.replace(/[\s]+/g, '') !== consumed.replace(/[\s]+/g, '')) {
          return null;
        }
        return out;
      }
      static fromMatrix(other) { return new DOMMatrix(other); }
      static fromFloat32Array(a) { return new DOMMatrix(Array.from(a)); }
      static fromFloat64Array(a) { return new DOMMatrix(Array.from(a)); }
    }
    class DOMMatrix extends DOMMatrixReadOnly {
      multiplySelf(other) { Object.assign(this, this.multiply(other)); return this; }
      translateSelf(tx, ty, tz) { Object.assign(this, this.translate(tx, ty, tz)); return this; }
      scaleSelf(sx, sy, sz) { Object.assign(this, this.scale(sx, sy, sz)); return this; }
      rotateSelf(rx, ry, rz) {
        Object.assign(this, this.rotate(rx, ry, rz)); return this;
      }
      rotateAxisAngleSelf(x, y, z, deg) {
        Object.assign(this, this.rotateAxisAngle(x, y, z, deg)); return this;
      }
      scale3dSelf(scale, ox, oy, oz) {
        Object.assign(this, this.scale3d(scale, ox, oy, oz)); return this;
      }
      skewXSelf(deg) { Object.assign(this, this.skewX(deg)); return this; }
      skewYSelf(deg) { Object.assign(this, this.skewY(deg)); return this; }
      invertSelf() { Object.assign(this, this.inverse()); return this; }
      static fromMatrix(other) { return new DOMMatrix(other); }
      static fromFloat32Array(a) { return new DOMMatrix(Array.from(a)); }
      static fromFloat64Array(a) { return new DOMMatrix(Array.from(a)); }
    }
    G.DOMMatrixReadOnly = DOMMatrixReadOnly;
    G.DOMMatrix = DOMMatrix;
  }
  if (typeof G.ImageData === 'undefined') {
    class ImageData {
      constructor(a, b, c) {
        if (a instanceof Uint8ClampedArray) {
          this.data = a;
          this.width = b;
          this.height = c !== undefined ? c : a.length / 4 / b;
        } else {
          this.width = a; this.height = b;
          this.data = new Uint8ClampedArray(a * b * 4);
        }
        this.colorSpace = 'srgb';
      }
    }
    G.ImageData = ImageData;
  }

  // ------------------------------------------------ Event types
  const eventClass = (name, base, props) => {
    if (typeof G[name] !== 'undefined') return;
    const Base = G[base] || G.Event;
    const cls = class extends Base {
      constructor(type, init) {
        super(type, init);
        const o = init || {};
        for (const [prop, dflt] of Object.entries(props)) {
          this[prop] = o[prop] !== undefined ? o[prop] : dflt;
        }
      }
    };
    Object.defineProperty(cls, 'name', { value: name });
    G[name] = cls;
  };
  eventClass('PointerEvent', 'MouseEvent', {
    pointerId: 0, width: 1, height: 1, pressure: 0, tangentialPressure: 0,
    tiltX: 0, tiltY: 0, twist: 0, pointerType: '', isPrimary: false,
  });
  eventClass('DragEvent', 'MouseEvent', { dataTransfer: null });
  eventClass('ClipboardEvent', 'Event', { clipboardData: null });
  eventClass('StorageEvent', 'Event', {
    key: null, oldValue: null, newValue: null, url: '', storageArea: null,
  });
  eventClass('PromiseRejectionEvent', 'Event', { promise: null, reason: undefined });
  eventClass('BeforeUnloadEvent', 'Event', { returnValue: '' });
  eventClass('AnimationEvent', 'Event', {
    animationName: '', elapsedTime: 0, pseudoElement: '',
  });
  eventClass('TransitionEvent', 'Event', {
    propertyName: '', elapsedTime: 0, pseudoElement: '',
  });
  eventClass('DeviceMotionEvent', 'Event', {
    acceleration: null, accelerationIncludingGravity: null,
    rotationRate: null, interval: 0,
  });
  eventClass('DeviceOrientationEvent', 'Event', {
    alpha: null, beta: null, gamma: null, absolute: false,
  });
  def(G, 'DataTransfer', class DataTransfer {
    constructor() {
      this._data = new Map();
      this.dropEffect = 'none'; this.effectAllowed = 'uninitialized';
      this.files = []; this.items = []; this.types = [];
    }
    setData(format, data) {
      this._data.set(String(format).toLowerCase(), String(data));
      this.types = Array.from(this._data.keys());
    }
    getData(format) { return this._data.get(String(format).toLowerCase()) || ''; }
    clearData(format) {
      if (format) this._data.delete(String(format).toLowerCase());
      else this._data.clear();
      this.types = Array.from(this._data.keys());
    }
    setDragImage() {}
  });

  // ---------------------------------------------------- scheduler
  if (typeof G.scheduler === 'undefined') {
    const tasks = { 'user-blocking': [], 'user-visible': [], 'background': [] };
    let scheduled = false;
    const run = () => {
      scheduled = false;
      for (const prio of ['user-blocking', 'user-visible', 'background']) {
        const item = tasks[prio].shift();
        if (item) {
          if (item.signal && item.signal.aborted) item.reject(item.signal.reason);
          else {
            try { item.resolve(item.fn()); } catch (e) { item.reject(e); }
          }
          break;
        }
      }
      if (Object.values(tasks).some((q) => q.length)) schedule();
    };
    const schedule = () => {
      if (!scheduled) { scheduled = true; setTimeout(run, 0); }
    };
    G.scheduler = {
      postTask(fn, options) {
        const o = options || {};
        const prio = tasks[o.priority] ? o.priority : 'user-visible';
        return new Promise((resolve, reject) => {
          const item = { fn, resolve, reject, signal: o.signal };
          const enqueue = () => { tasks[prio].push(item); schedule(); };
          if (o.delay) setTimeout(enqueue, o.delay);
          else enqueue();
        });
      },
      yield(options) {
        return this.postTask(() => undefined, options);
      },
    };
    G.TaskController = class TaskController extends AbortController {
      constructor(init) {
        super();
        this._priority = (init && init.priority) || 'user-visible';
        const self = this;
        Object.defineProperty(this.signal, 'priority', {
          get: () => self._priority, configurable: true,
        });
      }
      setPriority(p) { this._priority = p; }
    };
    G.TaskPriorityChangeEvent = class extends Event {
      constructor(type, init) {
        super(type, init);
        this.previousPriority = init && init.previousPriority;
      }
    };
  }

  // -------------------------------------------------- navigator.*
  const nav = G.navigator;
  if (nav) {
    defGet(nav, 'hardwareConcurrency', () => G.__pluto_cores || 4);
    defGet(nav, 'maxTouchPoints', () => 0);
    defGet(nav, 'cookieEnabled', () => true);
    defGet(nav, 'doNotTrack', () => null);
    defGet(nav, 'appVersion', () => String(nav.userAgent || '').replace(/^Mozilla\//, ''));
    defGet(nav, 'appName', () => 'Netscape');
    defGet(nav, 'appCodeName', () => 'Mozilla');
    defGet(nav, 'product', () => 'Gecko');
    defGet(nav, 'productSub', () => '20030107');
    defGet(nav, 'vendorSub', () => '');
    // Stage 1D identity coherence: `pdfViewerEnabled` /
    // `plugins` / `mimeTypes` are Window-Navigator surface.
    // Pluto has no PDF viewer and no plugins, so the honest
    // shape is `false` + EMPTY PluginArray/MimeTypeArray
    // (length 0, item/namedItem -> null) — present so
    // `navigator.plugins.length` feature-detection does not
    // throw, never populated with fake PDF plugins. The
    // permissions/devices family re-homes these on
    // Navigator.prototype; this is the pre-family shape.
    if (realm === 'page') defGet(nav, 'pdfViewerEnabled', () => false);
    defGet(nav, 'webdriver', () => false);
    // `vendor` follows the claimed UA live: 'Google Inc.'
    // for a Chrome/Edge claim, 'Apple Computer, Inc.' for
    // Safari/WebKit, '' for Pluto/Firefox.
    try {
      Object.defineProperty(nav, 'vendor', {
        get: () => {
          const ua = String(nav.userAgent || '');
          if (/Chrome\/\d|CriOS\/\d|Edg\/\d/.test(ua)) {
            return 'Google Inc.';
          }
          if (/Firefox\/\d|FxiOS\/|Pluto\//.test(ua)) return '';
          return /Safari\/|AppleWebKit\//.test(ua)
            ? 'Apple Computer, Inc.' : '';
        },
        configurable: true, enumerable: true,
      });
    } catch (e) { /* frozen navigator: leave as installed */ }
    if (realm === 'page') {
      const emptyArrayLike = (tag, extra) => {
        const proto = { length: 0,
          item: () => null, namedItem: () => null };
        if (extra) proto.refresh = () => undefined;
        Object.defineProperty(proto, Symbol.toStringTag,
          { value: tag, configurable: true });
        Object.defineProperty(proto, Symbol.iterator, {
          value: function* () {}, writable: true,
          configurable: true,
        });
        const ctor = function () {
          throw new TypeError('Illegal constructor');
        };
        Object.defineProperty(ctor, 'name', { value: tag });
        ctor.prototype = proto;
        Object.defineProperty(proto, 'constructor',
          { value: ctor, writable: true, configurable: true });
        if (typeof G[tag] !== 'function') {
          try {
            Object.defineProperty(G, tag, {
              value: ctor, writable: true, configurable: true,
            });
          } catch (e) {}
        }
        return Object.create(proto);
      };
      if (!('plugins' in nav)) {
        try {
          Object.defineProperty(nav, 'plugins', {
            value: emptyArrayLike('PluginArray', true),
            configurable: true, enumerable: true,
          });
        } catch (e) {}
      }
      if (!('mimeTypes' in nav)) {
        try {
          Object.defineProperty(nav, 'mimeTypes', {
            value: emptyArrayLike('MimeTypeArray', false),
            configurable: true, enumerable: true,
          });
        } catch (e) {}
      }
    }
    // vibrate/sendBeacon/share are Window Navigator only.
    if (realm === 'page') def(nav, 'vibrate', () => false);
    if (realm === 'page') def(nav, 'sendBeacon', (url, data) => {
      try {
        let body = data;
        const headers = {};
        if (data instanceof Blob) {
          if (data.type) headers['Content-Type'] = data.type;
        } else if (typeof data === 'string') {
          headers['Content-Type'] = 'text/plain;charset=UTF-8';
        } else if (data instanceof URLSearchParams) {
          headers['Content-Type'] = 'application/x-www-form-urlencoded;charset=UTF-8';
          body = data.toString();
        } else if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) {
          // fetch accepts views directly.
        } else if (data != null && !(data instanceof FormData)) {
          return false;
        }
        const p = G.fetch(String(url), {
          method: 'POST', body, headers, keepalive: true,
          credentials: 'include',
        });
        if (p && p.catch) p.catch(() => {});
        return true;
      } catch (e) { return false; }
    });
    if (realm === 'page') {
      def(nav, 'canShare', () => false);
      def(nav, 'share', () => Promise.reject(new DOMException(
        'No share target available', 'NotAllowedError')));
    }
    if (!('userAgentData' in nav)) {
      const ua = String(nav.userAgent || '');
      // Stage 1D: Firefox/Safari/CriOS/FxiOS claims have
      // NO userAgentData (no UA-CH there) — the property
      // exists and reads `undefined`, never a Pluto-branded
      // object under a foreign UA. The permissions/devices
      // family re-derives this live on Navigator.prototype;
      // this snapshot covers the pre-family window.
      const hasUad = /Chrome\/\d|Edg\/\d|Pluto\//.test(ua);
      const chrome = /Chrome\/(\d+)/.exec(ua) || /CriOS\/(\d+)/.exec(ua);
      const edge = /Edg\/(\d+)/.exec(ua);
      const pluto = /Pluto\/([0-9.]+)/.exec(ua);
      // Real full versions parsed from the claimed UA
      // string itself (never '0.0.0.0').
      const fullOf = (re) => {
        const m = re.exec(ua);
        return m ? m[1] : null;
      };
      const uaFullVersion = fullOf(/Edg\/([0-9.]+)/) ||
        fullOf(/Chrome\/([0-9.]+)/) || fullOf(/CriOS\/([0-9.]+)/) ||
        (pluto ? pluto[1] : '0');
      const brands = edge
        ? [{ brand: 'Chromium', version: edge[1] },
           { brand: 'Microsoft Edge', version: edge[1] },
           { brand: 'Not-A.Brand', version: '99' }]
        : chrome
        ? [{ brand: 'Chromium', version: chrome[1] },
           { brand: 'Google Chrome', version: chrome[1] },
           { brand: 'Not-A.Brand', version: '99' }]
        : [{ brand: 'Pluto',
             version: pluto ? pluto[1].split('.')[0] : '0' },
           { brand: 'Not-A.Brand', version: '99' }];
      const uadPlatform = /Windows NT/.test(ua) ? 'Windows'
        : /iPhone|iPad/.test(ua) ? 'iOS'
        : /Android/.test(ua) ? 'Android'
        : /Macintosh|Mac OS X/.test(ua) ? 'macOS'
        : /FreeBSD/.test(ua) ? 'FreeBSD' : 'Linux';
      const uadMobile = /Mobile|iPhone/.test(ua);
      const uad = {
        brands, mobile: uadMobile, platform: uadPlatform,
        getHighEntropyValues(hints) {
          const out = { brands, mobile: uadMobile, platform: uadPlatform };
          for (const h of hints || []) {
            if (h === 'architecture') out.architecture = 'x86';
            else if (h === 'bitness') out.bitness = '64';
            else if (h === 'model') out.model = '';
            else if (h === 'platformVersion') out.platformVersion = '';
            else if (h === 'uaFullVersion') out.uaFullVersion = uaFullVersion;
            else if (h === 'fullVersionList') {
              out.fullVersionList = brands.map((b) => ({
                brand: b.brand,
                version: b.brand === 'Not-A.Brand'
                  ? '99.0.0.0' : uaFullVersion,
              }));
            } else if (h === 'wow64') out.wow64 = false;
            else if (h === 'formFactors') out.formFactors = [uadMobile ? 'Mobile' : 'Desktop'];
          }
          return Promise.resolve(out);
        },
        toJSON() { return { brands, mobile: uadMobile, platform: uadPlatform }; },
      };
      try {
        Object.defineProperty(nav, 'userAgentData', {
          value: hasUad ? uad : undefined,
          configurable: true, enumerable: true,
        });
      } catch (e) {}
    }
    if (!('locks' in nav)) {
      // Web Locks, real within this realm: exclusive/shared
      // queueing per name, steal/ifAvailable, query snapshot.
      const held = new Map(); // name -> {mode, count}
      const queues = new Map(); // name -> [waiters]
      const canGrant = (name, mode) => {
        const h = held.get(name);
        if (!h) return true;
        return mode === 'shared' && h.mode === 'shared';
      };
      const grant = (name, mode) => {
        const h = held.get(name);
        if (h) h.count++;
        else held.set(name, { mode, count: 1 });
      };
      const release = (name) => {
        const h = held.get(name);
        if (h) { h.count--; if (h.count <= 0) held.delete(name); }
        const q = queues.get(name) || [];
        while (q.length && canGrant(name, q[0].mode)) {
          const w = q.shift();
          grant(name, w.mode);
          w.resolve();
          if (w.mode === 'exclusive') break;
        }
      };
      const locks = {
        async request(name, optionsOrCallback, maybeCallback) {
          const options = typeof optionsOrCallback === 'function'
            ? {} : (optionsOrCallback || {});
          const callback = typeof optionsOrCallback === 'function'
            ? optionsOrCallback : maybeCallback;
          const mode = options.mode || 'exclusive';
          const key = String(name);
          if (options.signal && options.signal.aborted) {
            throw options.signal.reason;
          }
          if (canGrant(key, mode) && !(queues.get(key) || []).length) {
            grant(key, mode);
          } else if (options.ifAvailable) {
            return callback(null);
          } else if (options.steal) {
            held.delete(key);
            grant(key, mode);
          } else {
            await new Promise((resolve, reject) => {
              const waiter = { mode, resolve, reject };
              if (!queues.has(key)) queues.set(key, []);
              queues.get(key).push(waiter);
              if (options.signal) {
                options.signal.addEventListener('abort', () => {
                  const q = queues.get(key) || [];
                  const i = q.indexOf(waiter);
                  if (i >= 0) {
                    q.splice(i, 1);
                    reject(options.signal.reason);
                  }
                }, { once: true });
              }
            });
          }
          try {
            return await callback({ name: key, mode });
          } finally {
            release(key);
          }
        },
        async query() {
          const heldList = [];
          for (const [name, h] of held) {
            for (let i = 0; i < h.count; i++) {
              heldList.push({ name, mode: h.mode, clientId: '' });
            }
          }
          const pending = [];
          for (const [name, q] of queues) {
            for (const w of q) pending.push({ name, mode: w.mode, clientId: '' });
          }
          return { held: heldList, pending };
        },
      };
      try {
        Object.defineProperty(nav, 'locks', {
          value: locks, configurable: true, enumerable: true,
        });
      } catch (e) {}
      def(G, 'LockManager', illegal('LockManager'));
      def(G, 'Lock', illegal('Lock'));
    }
    if (nav.mediaDevices) {
      def(nav.mediaDevices, 'enumerateDevices', () => Promise.resolve([]));
      def(nav.mediaDevices, 'getSupportedConstraints', () => ({}));
    }
    defGet(nav, 'scheduling', () => ({
      isInputPending: () => false,
    }));
  }

  // ----------------------------------------- secure context etc
  if (typeof G.isSecureContext === 'undefined') {
    const proto = G.location ? G.location.protocol : '';
    const host = G.location ? G.location.hostname : '';
    G.isSecureContext = proto === 'https:' || proto === 'file:' ||
      host === 'localhost' || host === '127.0.0.1' || host === '[::1]';
  }
  def(G, 'crossOriginIsolated', false);
  defGet(G, 'origin', () => G.location ? G.location.origin : 'null');

  if (realm === 'page') {
    // visualViewport: tracks window size/scroll, fires resize
    // with the window. Pinch zoom does not exist in Pluto, so
    // scale is honestly 1.
    if (typeof G.visualViewport === 'undefined') {
      const vv = {
        onresize: null, onscroll: null,
        get width() { return G.innerWidth; },
        get height() { return G.innerHeight; },
        get scale() { return 1; },
        get offsetLeft() { return 0; },
        get offsetTop() { return 0; },
        get pageLeft() { return G.scrollX || 0; },
        get pageTop() { return G.scrollY || 0; },
      };
      const lt = wireListeners(vv, ['resize', 'scroll']);
      G.addEventListener('resize', () => lt.fire('resize', new Event('resize')));
      G.addEventListener('scroll', () => lt.fire('scroll', new Event('scroll')));
      G.visualViewport = vv;
      def(G, 'VisualViewport', illegal('VisualViewport'));
    }
    if (G.screen && !('orientation' in G.screen)) {
      const orientation = {
        get type() {
          return G.innerWidth >= G.innerHeight
            ? 'landscape-primary' : 'portrait-primary';
        },
        get angle() { return 0; },
        onchange: null,
        lock() {
          return Promise.reject(new DOMException(
            'Screen orientation lock is not supported', 'NotSupportedError'));
        },
        unlock() {},
      };
      wireListeners(orientation, ['change']);
      try {
        Object.defineProperty(G.screen, 'orientation', {
          value: orientation, configurable: true, enumerable: true,
        });
      } catch (e) {}
      def(G, 'ScreenOrientation', illegal('ScreenOrientation'));
    }
  }

  // ------------------------------------------------ page realm
  // Deferred until a document is attached: bindings install at
  // realm creation, before the host document exists, and the
  // `document` getter throws until then. Rust calls
  // __pluto_install_page178 from set_dom_host.
  const installPage178 = () => {
    if (G.__pluto_page178_done) return;
    let doc;
    try { doc = G.document; } catch (e) { return; }
    if (!doc) return;
    G.__pluto_page178_done = true;
    const EP = G.Element && G.Element.prototype;
    const NP = G.Node && G.Node.prototype;

    // ---- window extras
    defGet(G, 'frames', () => G);
    // window.chrome: present only under a Chrome/Edge UA claim
    // (Google gets Chrome, record 95) so environment checks
    // agree with the wire; absent under Pluto/Firefox/Safari.
    defGet(G, 'chrome', () => {
      const ua = String((G.navigator && G.navigator.userAgent) || '');
      if (!/Chrome\/\d|CriOS\/\d|Edg\/\d/.test(ua)) return undefined;
      if (!G.__pluto_chrome) {
        G.__pluto_chrome = {
          runtime: {},
          loadTimes: () => ({}),
          csi: () => ({}),
          app: { isInstalled: false },
        };
      }
      return G.__pluto_chrome;
    });
    defGet(G, 'length', () => {
      try { return doc.querySelectorAll('iframe,frame').length; }
      catch (e) { return 0; }
    });
    let statusText = '';
    defGet(G, 'status', () => statusText, (v) => { statusText = String(v); });
    defGet(G, 'defaultStatus', () => statusText, (v) => { statusText = String(v); });
    def(G, 'moveTo', () => {});
    def(G, 'moveBy', () => {});
    def(G, 'resizeTo', () => {});
    def(G, 'resizeBy', () => {});
    defGet(G, 'outerWidth', () => G.innerWidth);
    defGet(G, 'outerHeight', () => G.innerHeight);
    defGet(G, 'screenX', () => 0);
    defGet(G, 'screenY', () => 0);
    defGet(G, 'screenLeft', () => 0);
    defGet(G, 'screenTop', () => 0);
    defGet(G, 'scrollX', () => doc.documentElement ? doc.documentElement.scrollLeft || 0 : 0);
    defGet(G, 'scrollY', () => doc.documentElement ? doc.documentElement.scrollTop || 0 : 0);
    defGet(G, 'pageXOffset', () => G.scrollX);
    defGet(G, 'pageYOffset', () => G.scrollY);
    for (const bar of ['locationbar', 'toolbar', 'menubar', 'personalbar',
      'scrollbars', 'statusbar']) {
      def(G, bar, { visible: true });
    }
    def(G, 'find', (text) => {
      if (!text) return false;
      const sel = G.getSelection && G.getSelection();
      const body = doc.body;
      if (!body || !body.innerText || !body.innerText.includes(String(text))) {
        return false;
      }
      // Select the first text node containing the string.
      const walker = doc.createTreeWalker
        ? doc.createTreeWalker(body, 4 /* SHOW_TEXT */) : null;
      if (walker && sel) {
        let node;
        while ((node = walker.nextNode())) {
          const i = node.textContent.indexOf(String(text));
          if (i >= 0) {
            const range = doc.createRange();
            range.setStart(node, i);
            range.setEnd(node, i + String(text).length);
            sel.removeAllRanges();
            sel.addRange(range);
            return true;
          }
        }
      }
      return true;
    });
    def(G, 'print', () => {
      G.dispatchEvent(new Event('beforeprint'));
      G.dispatchEvent(new Event('afterprint'));
    });

    // ---- history / location
    if (G.history && !('scrollRestoration' in G.history)) {
      let sr = 'auto';
      Object.defineProperty(G.history, 'scrollRestoration', {
        get: () => sr,
        set: (v) => {
          if (v !== 'auto' && v !== 'manual') {
            throw new TypeError('Invalid scrollRestoration: ' + v);
          }
          sr = v;
        },
        configurable: true, enumerable: true,
      });
    }
    if (G.location && !('ancestorOrigins' in G.location)) {
      const list = [];
      list.item = (i) => (i in list ? list[i] : null);
      list.contains = (s) => list.includes(s);
      try {
        Object.defineProperty(G.location, 'ancestorOrigins', {
          value: list, configurable: true, enumerable: true,
        });
      } catch (e) {}
    }

    // ---- document properties
    let readyState = 'loading';
    defGet(doc, 'readyState', () => readyState);
    doc.addEventListener('DOMContentLoaded', () => {
      if (readyState === 'loading') readyState = 'interactive';
    });
    G.addEventListener('load', () => { readyState = 'complete'; });
    defGet(doc, 'hidden', () => false);
    defGet(doc, 'visibilityState', () => 'visible');
    defGet(doc, 'referrer', () => G.__pluto_referrer || '');
    defGet(doc, 'characterSet', () => 'UTF-8');
    defGet(doc, 'charset', () => 'UTF-8');
    defGet(doc, 'inputEncoding', () => 'UTF-8');
    defGet(doc, 'compatMode', () => 'CSS1Compat');
    defGet(doc, 'lastModified', () => {
      const d = new Date();
      const p = (n) => String(n).padStart(2, '0');
      return p(d.getMonth() + 1) + '/' + p(d.getDate()) + '/' +
        d.getFullYear() + ' ' + p(d.getHours()) + ':' +
        p(d.getMinutes()) + ':' + p(d.getSeconds());
    });
    defGet(doc, 'URL', () => G.location.href);
    defGet(doc, 'documentURI', () => G.location.href);
    defGet(doc, 'domain', () => G.location.hostname,
      () => { /* setting domain is a no-op in modern browsers */ });
    defGet(doc, 'defaultView', () => G);
    defGet(doc, 'scrollingElement', () => doc.documentElement);
    defGet(doc, 'doctype', () => {
      for (const n of doc.childNodes) if (n.nodeType === 10) return n;
      return null;
    });
    defGet(doc, 'fullscreenElement', () => null);
    defGet(doc, 'fullscreenEnabled', () => false);
    defGet(doc, 'pictureInPictureElement', () => null);
    defGet(doc, 'pictureInPictureEnabled', () => false);
    defGet(doc, 'designMode', () => 'off', () => {});
    def(doc, 'hasFocus', () => true);
    def(doc, 'exitFullscreen', () => Promise.resolve());
    def(doc, 'exitPictureInPicture', () => Promise.resolve());
    def(doc, 'caretRangeFromPoint', (x, y) => {
      const el = doc.elementFromPoint(x, y);
      if (!el) return null;
      const range = doc.createRange();
      range.setStart(el, 0);
      range.collapse(true);
      return range;
    });
    def(doc, 'caretPositionFromPoint', (x, y) => {
      const range = doc.caretRangeFromPoint(x, y);
      if (!range) return null;
      return {
        offsetNode: range.startContainer, offset: range.startOffset,
        getClientRect: () => range.getBoundingClientRect
          ? range.getBoundingClientRect() : null,
      };
    });
    const collection = (selector) => {
      const list = Array.from(doc.querySelectorAll(selector));
      list.item = (i) => (i in list ? list[i] : null);
      list.namedItem = (name) => list.find((el) =>
        el.id === name || el.getAttribute && el.getAttribute('name') === name) || null;
      for (const el of list) {
        const key = el.id || (el.getAttribute && el.getAttribute('name'));
        if (key && !(key in list)) list[key] = el;
      }
      return list;
    };
    for (const [prop, sel] of [
      ['links', 'a[href],area[href]'], ['scripts', 'script'],
      ['embeds', 'embed'], ['plugins', 'embed'], ['anchors', 'a[name]'],
      ['applets', 'applet'], ['all', '*'],
    ]) {
      defGet(doc, prop, () => collection(sel));
    }
    def(doc, 'importNode', (node, deep) => node.cloneNode(!!deep));
    def(doc, 'adoptNode', (node) => node);
    def(doc, 'execCommand', (command) => {
      const cmd = String(command).toLowerCase();
      if (cmd === 'selectall') {
        const sel = G.getSelection();
        if (sel && doc.body) {
          sel.removeAllRanges();
          const range = doc.createRange();
          range.selectNodeContents(doc.body);
          sel.addRange(range);
          return true;
        }
        return false;
      }
      if (cmd === 'copy' || cmd === 'cut') {
        const sel = G.getSelection();
        const text = sel ? String(sel) : '';
        if (text && nav && nav.clipboard && nav.clipboard.writeText) {
          nav.clipboard.writeText(text).catch(() => {});
          return true;
        }
        return false;
      }
      if (cmd === 'paste') return false;
      return false;
    });
    def(doc, 'queryCommandSupported', (command) =>
      ['selectall', 'copy', 'cut'].includes(String(command).toLowerCase()));
    def(doc, 'queryCommandEnabled', (command) =>
      doc.queryCommandSupported(command));
    def(doc, 'queryCommandState', () => false);
    def(doc, 'queryCommandValue', () => '');

    // TreeWalker / NodeIterator over the live DOM.
    const SHOW_ALL = 0xFFFFFFFF;
    const acceptNode = (filter, node) => {
      if (!filter) return 1;
      const fn = typeof filter === 'function' ? filter : filter.acceptNode;
      if (!fn) return 1;
      return fn.call(filter, node);
    };
    const matchesWhat = (node, what) => {
      if (what === SHOW_ALL || what === undefined) return true;
      return (what & (1 << (node.nodeType - 1))) !== 0;
    };
    const walkNodes = (root, what, filter) => {
      const out = [];
      const visit = (node) => {
        for (const child of node.childNodes || []) {
          if (matchesWhat(child, what)) {
            const verdict = acceptNode(filter, child);
            if (verdict === 1) out.push(child);
            if (verdict !== 2) visit(child);
          } else visit(child);
        }
      };
      visit(root);
      return out;
    };
    if (typeof G.TreeWalker === 'undefined') {
      class TreeWalker {
        constructor(root, what, filter) {
          this.root = root;
          this.whatToShow = what === undefined ? SHOW_ALL : what;
          this.filter = filter || null;
          this.currentNode = root;
          this._nodes = null;
          this._index = -1;
        }
        _refresh() {
          this._nodes = walkNodes(this.root, this.whatToShow, this.filter);
          this._index = this._nodes.indexOf(this.currentNode);
        }
        nextNode() {
          this._refresh();
          const next = this._nodes[this._index + 1];
          if (!next) return null;
          this.currentNode = next;
          return next;
        }
        previousNode() {
          this._refresh();
          const prev = this._index > 0 ? this._nodes[this._index - 1] : null;
          if (!prev) return null;
          this.currentNode = prev;
          return prev;
        }
        parentNode() {
          let p = this.currentNode.parentNode;
          while (p && p !== this.root) {
            if (matchesWhat(p, this.whatToShow) &&
                acceptNode(this.filter, p) === 1) {
              this.currentNode = p;
              return p;
            }
            p = p.parentNode;
          }
          return null;
        }
        firstChild() {
          this._refresh();
          const hit = this._nodes.find((n) => n.parentNode === this.currentNode);
          if (!hit) return null;
          this.currentNode = hit;
          return hit;
        }
        lastChild() {
          this._refresh();
          const kids = this._nodes.filter((n) => n.parentNode === this.currentNode);
          if (!kids.length) return null;
          this.currentNode = kids[kids.length - 1];
          return this.currentNode;
        }
        nextSibling() {
          this._refresh();
          const sibs = this._nodes.filter((n) =>
            n.parentNode === this.currentNode.parentNode);
          const i = sibs.indexOf(this.currentNode);
          if (i < 0 || i + 1 >= sibs.length) return null;
          this.currentNode = sibs[i + 1];
          return this.currentNode;
        }
        previousSibling() {
          this._refresh();
          const sibs = this._nodes.filter((n) =>
            n.parentNode === this.currentNode.parentNode);
          const i = sibs.indexOf(this.currentNode);
          if (i <= 0) return null;
          this.currentNode = sibs[i - 1];
          return this.currentNode;
        }
      }
      G.TreeWalker = TreeWalker;
      def(doc, 'createTreeWalker', (root, what, filter) =>
        new TreeWalker(root, what, filter));
    }
    if (typeof G.NodeIterator === 'undefined') {
      class NodeIterator {
        constructor(root, what, filter) {
          this.root = root;
          this.whatToShow = what === undefined ? SHOW_ALL : what;
          this.filter = filter || null;
          this.referenceNode = root;
          this.pointerBeforeReferenceNode = true;
          this._index = -1;
        }
        _nodes() { return walkNodes(this.root, this.whatToShow, this.filter); }
        nextNode() {
          const nodes = this._nodes();
          const next = nodes[this._index + 1];
          if (!next) return null;
          this._index++;
          this.referenceNode = next;
          this.pointerBeforeReferenceNode = false;
          return next;
        }
        previousNode() {
          const nodes = this._nodes();
          if (this._index <= 0) return null;
          this._index--;
          const prev = nodes[this._index];
          this.referenceNode = prev;
          this.pointerBeforeReferenceNode = true;
          return prev;
        }
        detach() {}
      }
      G.NodeIterator = NodeIterator;
      def(doc, 'createNodeIterator', (root, what, filter) =>
        new NodeIterator(root, what, filter));
    }
    def(G, 'NodeFilter', {
      FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3,
      SHOW_ALL, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4,
      SHOW_CDATA_SECTION: 8, SHOW_ENTITY_REFERENCE: 16, SHOW_ENTITY: 32,
      SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128,
      SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512,
      SHOW_DOCUMENT_FRAGMENT: 1024, SHOW_NOTATION: 2048,
    });

    // ---- CSSStyleSheet / document.styleSheets / adopted
    const parseRules = (text) => {
      const rules = [];
      const src = String(text || '').replace(/\/\*[\s\S]*?\*\//g, '');
      let i = 0;
      while (i < src.length) {
        while (i < src.length && /\s/.test(src[i])) i++;
        if (i >= src.length) break;
        const brace = src.indexOf('{', i);
        const semi = src.indexOf(';', i);
        if (semi >= 0 && (brace < 0 || semi < brace) && src[i] === '@') {
          rules.push(src.slice(i, semi + 1).trim());
          i = semi + 1;
          continue;
        }
        if (brace < 0) break;
        let depth = 0, j = brace;
        for (; j < src.length; j++) {
          if (src[j] === '{') depth++;
          else if (src[j] === '}') { depth--; if (depth === 0) { j++; break; } }
        }
        rules.push(src.slice(i, j).trim());
        i = j;
      }
      return rules.filter(Boolean).map((cssText) => {
        const m = /^([^{]+)\{([\s\S]*)\}$/.exec(cssText);
        const rule = { cssText, type: 1, parentStyleSheet: null };
        if (m && !m[1].trim().startsWith('@')) {
          rule.selectorText = m[1].trim();
          const decls = {};
          for (const decl of m[2].split(';')) {
            const c = decl.indexOf(':');
            if (c > 0) {
              decls[decl.slice(0, c).trim()] = decl.slice(c + 1).trim()
                .replace(/!important$/, '').trim();
            }
          }
          rule.style = Object.assign(decls, {
            cssText: m[2].trim(),
            getPropertyValue: (p) => decls[p] || '',
            setProperty: (p, v) => { decls[p] = v; },
            removeProperty: (p) => { const v = decls[p] || ''; delete decls[p]; return v; },
          });
        } else if (m && m[1].trim().startsWith('@media')) {
          rule.type = 4;
          rule.conditionText = m[1].trim().slice(6).trim();
          rule.cssRules = parseRules(m[2]);
        } else if (cssText.startsWith('@import')) {
          rule.type = 3;
          const href = /url\(["']?([^"')]+)|["']([^"']+)["']/.exec(cssText);
          rule.href = href ? (href[1] || href[2]) : '';
        }
        return rule;
      });
    };
    if (typeof G.CSSStyleSheet === 'undefined') {
      class CSSStyleSheet {
        constructor(options) {
          this._constructed = true;
          this._text = '';
          this._ownerNode = null;
          this.href = null;
          this.title = '';
          this.disabled = false;
          this.media = { mediaText: (options && options.media) || '' };
          this.type = 'text/css';
          this.parentStyleSheet = null;
        }
        get cssRules() {
          const rules = parseRules(this._text);
          for (const r of rules) r.parentStyleSheet = this;
          return rules;
        }
        get rules() { return this.cssRules; }
        replaceSync(text) {
          this._text = String(text);
          syncAdopted();
        }
        replace(text) {
          this.replaceSync(text);
          return Promise.resolve(this);
        }
        insertRule(rule, index) {
          const rules = parseRules(this._text).map((r) => r.cssText);
          const at = index === undefined ? rules.length : index;
          if (at < 0 || at > rules.length) {
            throw new DOMException('Index out of bounds', 'IndexSizeError');
          }
          rules.splice(at, 0, String(rule));
          this._text = rules.join('\n');
          syncAdopted();
          return at;
        }
        deleteRule(index) {
          const rules = parseRules(this._text).map((r) => r.cssText);
          if (index < 0 || index >= rules.length) {
            throw new DOMException('Index out of bounds', 'IndexSizeError');
          }
          rules.splice(index, 1);
          this._text = rules.join('\n');
          syncAdopted();
        }
        addRule(selector, style, index) {
          return this.insertRule(selector + ' { ' + style + ' }', index);
        }
        removeRule(index) { this.deleteRule(index || 0); }
      }
      G.CSSStyleSheet = CSSStyleSheet;
      def(G, 'CSSRule', illegal('CSSRule'));
      def(G, 'CSSStyleRule', illegal('CSSStyleRule'));
      def(G, 'StyleSheet', illegal('StyleSheet'));
      def(G, 'StyleSheetList', illegal('StyleSheetList'));
      def(G, 'MediaList', illegal('MediaList'));
    }
    // Adopted sheets apply through managed <style> elements so
    // the host style pipeline picks them up for real.
    let adopted = [];
    const managedStyles = new Map();
    function syncAdopted() {
      for (const [sheet, el] of Array.from(managedStyles)) {
        if (!adopted.includes(sheet) || sheet.disabled) {
          el.remove();
          managedStyles.delete(sheet);
        } else if (el.textContent !== sheet._text) {
          el.textContent = sheet._text;
        }
      }
      for (const sheet of adopted) {
        if (sheet.disabled || managedStyles.has(sheet)) continue;
        const el = doc.createElement('style');
        el.setAttribute('data-pluto-adopted', '');
        el.textContent = sheet._text || '';
        (doc.head || doc.documentElement).appendChild(el);
        managedStyles.set(sheet, el);
      }
    }
    defGet(doc, 'adoptedStyleSheets', () => adopted.slice(), (sheets) => {
      adopted = Array.from(sheets || []);
      syncAdopted();
    });
    const sheetForElement = (el) => {
      const isLink = el.tagName === 'LINK';
      const sheet = new G.CSSStyleSheet();
      sheet._constructed = false;
      sheet._ownerNode = el;
      sheet.ownerNode = el;
      sheet.href = isLink ? (el.getAttribute('href') || null) : null;
      sheet.title = el.getAttribute('title') || '';
      sheet.media = { mediaText: el.getAttribute('media') || '' };
      Object.defineProperty(sheet, '_text', {
        get: () => isLink ? (el.__plutoSheetText || '') : el.textContent,
        set: (v) => { if (!isLink) el.textContent = v; },
        configurable: true,
      });
      Object.defineProperty(sheet, 'disabled', {
        get: () => el.hasAttribute('data-pluto-sheet-disabled'),
        set: (v) => {
          if (v) el.setAttribute('data-pluto-sheet-disabled', '');
          else el.removeAttribute('data-pluto-sheet-disabled');
          // Toggling a <style> disabled state re-applies via
          // removing/re-adding its text through the host's
          // style refresh: park the text while disabled.
          if (!isLink) {
            if (v && el.textContent) {
              el.__plutoParkedCss = el.textContent;
              el.textContent = '';
            } else if (!v && el.__plutoParkedCss !== undefined) {
              el.textContent = el.__plutoParkedCss;
              delete el.__plutoParkedCss;
            }
          }
        },
        configurable: true, enumerable: true,
      });
      return sheet;
    };
    defGet(doc, 'styleSheets', () => {
      const els = Array.from(doc.querySelectorAll('style,link[rel~="stylesheet"]'));
      const list = els.map(sheetForElement).concat(adopted);
      list.item = (i) => (i in list ? list[i] : null);
      return list;
    });
    for (const [ctor, tag] of [['HTMLStyleElement', 'style'],
      ['HTMLLinkElement', 'link']]) {
      const C = G[ctor];
      if (C && C.prototype) {
        defGet(C.prototype, 'sheet', function () { return sheetForElement(this); });
      }
    }
    // Shadow-root adopted sheets: same managed-style trick
    // inside the shadow tree.
    if (G.ShadowRoot && G.ShadowRoot.prototype) {
      const perRoot = new WeakMap();
      defGet(G.ShadowRoot.prototype, 'adoptedStyleSheets', function () {
        return (perRoot.get(this) || []).slice();
      }, function (sheets) {
        const prev = perRoot.get(this) || [];
        for (const el of Array.from(this.querySelectorAll('style[data-pluto-adopted]'))) {
          el.remove();
        }
        const next = Array.from(sheets || []);
        perRoot.set(this, next);
        for (const sheet of next) {
          if (sheet.disabled) continue;
          const el = doc.createElement('style');
          el.setAttribute('data-pluto-adopted', '');
          el.textContent = sheet._text || '';
          this.appendChild(el);
        }
        void prev;
      });
    }

    // ---- element reflection + methods
    if (EP) {
      const reflect = (prop, attr, kind) => {
        defGet(EP, prop, function () {
          const v = this.getAttribute(attr);
          if (kind === 'bool') return v !== null;
          if (kind === 'long') return v === null ? -1 : parseInt(v, 10) || 0;
          return v === null ? '' : v;
        }, function (v) {
          if (kind === 'bool') {
            if (v) this.setAttribute(attr, '');
            else this.removeAttribute(attr);
          } else this.setAttribute(attr, String(v));
        });
      };
      reflect('title', 'title');
      reflect('dir', 'dir');
      reflect('hidden', 'hidden', 'bool');
      reflect('inert', 'inert', 'bool');
      reflect('popover', 'popover');
      reflect('role', 'role');
      reflect('tabIndex', 'tabindex', 'long');
      reflect('accessKey', 'accesskey');
      reflect('draggable', 'draggable', 'bool');
      reflect('spellcheck', 'spellcheck', 'bool');
      reflect('autofocus', 'autofocus', 'bool');
      reflect('translate', 'translate', 'bool');
      defGet(EP, 'contentEditable', function () {
        const v = this.getAttribute('contenteditable');
        if (v === null) return 'inherit';
        return v === '' || v.toLowerCase() === 'true' ? 'true'
          : v.toLowerCase() === 'plaintext-only' ? 'plaintext-only' : 'false';
      }, function (v) {
        if (v === 'inherit') this.removeAttribute('contenteditable');
        else this.setAttribute('contenteditable', String(v));
      });
      defGet(EP, 'isContentEditable', function () {
        let el = this;
        while (el && el.getAttribute) {
          const v = el.getAttribute('contenteditable');
          if (v !== null) return v === '' || v.toLowerCase() !== 'false';
          el = el.parentElement;
        }
        return false;
      });
      // ARIA reflection (ariaLabel <-> aria-label, ...).
      const ariaProps = ['ariaAtomic','ariaAutoComplete','ariaBusy',
        'ariaChecked','ariaColCount','ariaColIndex','ariaColSpan',
        'ariaCurrent','ariaDescription','ariaDisabled','ariaExpanded',
        'ariaHasPopup','ariaHidden','ariaInvalid','ariaKeyShortcuts',
        'ariaLabel','ariaLevel','ariaLive','ariaModal','ariaMultiLine',
        'ariaMultiSelectable','ariaOrientation','ariaPlaceholder',
        'ariaPosInSet','ariaPressed','ariaReadOnly','ariaRequired',
        'ariaRoleDescription','ariaRowCount','ariaRowIndex','ariaRowSpan',
        'ariaSelected','ariaSetSize','ariaSort','ariaValueMax',
        'ariaValueMin','ariaValueNow','ariaValueText'];
      for (const prop of ariaProps) {
        const attr = 'aria-' + prop.slice(4)
          .replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()).replace(/^-/, '');
        defGet(EP, prop, function () { return this.getAttribute(attr); },
          function (v) {
            if (v === null || v === undefined) this.removeAttribute(attr);
            else this.setAttribute(attr, String(v));
          });
      }
      defGet(EP, 'part', function () {
        const el = this;
        const read = () => (el.getAttribute('part') || '').split(/\s+/).filter(Boolean);
        const write = (list) => el.setAttribute('part', list.join(' '));
        return {
          get length() { return read().length; },
          item: (i) => read()[i] ?? null,
          contains: (t) => read().includes(t),
          add: (...ts) => write(Array.from(new Set([...read(), ...ts]))),
          remove: (...ts) => write(read().filter((t) => !ts.includes(t))),
          toggle: (t, force) => {
            const has = read().includes(t);
            const want = force === undefined ? !has : !!force;
            if (want && !has) write([...read(), t]);
            if (!want && has) write(read().filter((x) => x !== t));
            return want;
          },
          replace: (a, b) => {
            if (!read().includes(a)) return false;
            write(read().map((t) => t === a ? b : t));
            return true;
          },
          get value() { return el.getAttribute('part') || ''; },
          set value(v) { el.setAttribute('part', v); },
          toString: () => el.getAttribute('part') || '',
          [Symbol.iterator]: () => read()[Symbol.iterator](),
        };
      });
      def(EP, 'getClientRects', function () {
        const r = this.getBoundingClientRect();
        const list = r.width || r.height ? [r] : [];
        list.item = (i) => list[i] ?? null;
        return list;
      });
      def(EP, 'checkVisibility', function (options) {
        const o = options || {};
        let el = this;
        while (el && el !== doc) {
          const cs = G.getComputedStyle(el);
          if (cs.display === 'none') return false;
          if (o.checkVisibilityCSS !== false &&
              (cs.visibility === 'hidden' || cs.visibility === 'collapse')) {
            return false;
          }
          if (o.checkOpacity && Number(cs.opacity) === 0) return false;
          el = el.parentElement;
        }
        if (o.checkContentVisibility) {
          const cs = G.getComputedStyle(this);
          if (cs.contentVisibility === 'hidden') return false;
        }
        return true;
      });
      defGet(EP, 'outerText', function () { return this.innerText; },
        function (v) {
          const text = doc.createTextNode(String(v));
          this.replaceWith(text);
        });
      defGet(EP, 'childElementCount', function () { return Array.from(this.children).filter((n) => n.nodeType === 1).length; });
      defGet(EP, 'firstElementChild', function () { return Array.from(this.children).find((n) => n.nodeType === 1) || null; });
      defGet(EP, 'lastElementChild', function () {
        const c = Array.from(this.children).filter((n) => n.nodeType === 1);
        return c[c.length - 1] || null;
      });
      defGet(EP, 'previousElementSibling', function () {
        let n = this.previousSibling;
        while (n && n.nodeType !== 1) n = n.previousSibling;
        return n || null;
      });
      // nextElementSibling may exist; defGet guards.
      defGet(EP, 'nextElementSibling', function () {
        let n = this.nextSibling;
        while (n && n.nodeType !== 1) n = n.nextSibling;
        return n || null;
      });
      // Pointer capture: track per element, fire got/lost.
      const captures = new WeakMap();
      def(EP, 'setPointerCapture', function (pointerId) {
        if (!captures.has(this)) captures.set(this, new Set());
        captures.get(this).add(pointerId);
        this.dispatchEvent(new G.PointerEvent('gotpointercapture',
          { pointerId, bubbles: true }));
      });
      def(EP, 'releasePointerCapture', function (pointerId) {
        const set = captures.get(this);
        if (!set || !set.has(pointerId)) {
          throw new DOMException('Invalid pointerId', 'NotFoundError');
        }
        set.delete(pointerId);
        this.dispatchEvent(new G.PointerEvent('lostpointercapture',
          { pointerId, bubbles: true }));
      });
      def(EP, 'hasPointerCapture', function (pointerId) {
        const set = captures.get(this);
        return !!set && set.has(pointerId);
      });
      def(EP, 'requestFullscreen', function () {
        return Promise.reject(new DOMException(
          'Fullscreen is not supported', 'NotSupportedError'));
      });
      def(EP, 'requestPointerLock', function () {
        return Promise.reject(new DOMException(
          'Pointer lock is not supported', 'NotSupportedError'));
      });
      // computedStyleMap / attributeStyleMap (read side real).
      const styleMapFor = (getDecls) => ({
        get(prop) {
          const v = getDecls()[prop];
          return v === undefined || v === '' ? null : new G.CSSStyleValue(v);
        },
        getAll(prop) {
          const v = this.get(prop);
          return v ? [v] : [];
        },
        has(prop) { return getDecls()[prop] !== undefined; },
        get size() { return Object.keys(getDecls()).length; },
        entries() {
          return Object.entries(getDecls())
            .map(([k, v]) => [k, [new G.CSSStyleValue(v)]])[Symbol.iterator]();
        },
        keys() { return Object.keys(getDecls())[Symbol.iterator](); },
        values() {
          return Object.values(getDecls())
            .map((v) => [new G.CSSStyleValue(v)])[Symbol.iterator]();
        },
        forEach(cb) {
          for (const [k, v] of Object.entries(getDecls())) {
            cb([new G.CSSStyleValue(v)], k, this);
          }
        },
        [Symbol.iterator]() { return this.entries(); },
      });
      def(G, 'CSSStyleValue', class CSSStyleValue {
        constructor(value) { this._value = String(value); }
        toString() { return this._value; }
        static parse(property, cssText) { return new CSSStyleValue(cssText); }
        static parseAll(property, cssText) { return [new CSSStyleValue(cssText)]; }
      });
      defGet(EP, 'computedStyleMap', function () {
        const el = this;
        return styleMapFor(() => {
          const cs = G.getComputedStyle(el);
          const out = {};
          for (const prop of cs) out[prop] = cs.getPropertyValue(prop);
          return out;
        });
      });
      defGet(EP, 'attributeStyleMap', function () {
        const el = this;
        const map = styleMapFor(() => {
          const out = {};
          const style = el.getAttribute('style') || '';
          for (const decl of style.split(';')) {
            const c = decl.indexOf(':');
            if (c > 0) out[decl.slice(0, c).trim()] = decl.slice(c + 1).trim();
          }
          return out;
        });
        map.set = (prop, value) => {
          el.style.setProperty(prop, String(value));
        };
        map.delete = (prop) => { el.style.removeProperty(prop); };
        map.clear = () => { el.removeAttribute('style'); };
        map.append = map.set;
        return map;
      });
      // Popover: state + events + display toggling. Top-layer
      // stacking/light-dismiss are not modelled (stated).
      const popoverState = new WeakMap();
      const setPopover = (el, show, source) => {
        const isOpen = !!popoverState.get(el);
        if (show === isOpen) {
          throw new DOMException(show
            ? 'Popover is already showing' : 'Popover is not showing',
            'InvalidStateError');
        }
        const before = new Event('beforetoggle', { cancelable: true });
        before.oldState = isOpen ? 'open' : 'closed';
        before.newState = show ? 'open' : 'closed';
        if (!el.dispatchEvent(before)) return;
        popoverState.set(el, show);
        if (show) {
          el.__plutoPopoverDisplay = el.style.display;
          if (!el.style.display || el.style.display === 'none') {
            el.style.display = 'block';
          }
        } else {
          el.style.display = el.__plutoPopoverDisplay || '';
        }
        const toggle = new Event('toggle');
        toggle.oldState = before.oldState;
        toggle.newState = before.newState;
        queueMicrotask(() => el.dispatchEvent(toggle));
        void source;
      };
      def(EP, 'showPopover', function (options) {
        setPopover(this, true, options && options.source);
      });
      def(EP, 'hidePopover', function () { setPopover(this, false); });
      def(EP, 'togglePopover', function (force) {
        const show = force === undefined ? !popoverState.get(this) : !!force;
        if (show !== !!popoverState.get(this)) setPopover(this, show);
        return show;
      });
      // attachInternals for form-associated custom elements.
      def(EP, 'attachInternals', function () {
        if (this.__plutoInternals) {
          throw new DOMException(
            'attachInternals already called', 'NotSupportedError');
        }
        const el = this;
        const states = new Set();
        const internals = {
          get shadowRoot() { return el.shadowRoot; },
          get form() {
            let n = el.parentElement;
            while (n) { if (n.tagName === 'FORM') return n; n = n.parentElement; }
            return null;
          },
          get labels() { return []; },
          states: {
            add: (s) => states.add(String(s)),
            delete: (s) => states.delete(String(s)),
            has: (s) => states.has(String(s)),
            clear: () => states.clear(),
            get size() { return states.size; },
            [Symbol.iterator]: () => states[Symbol.iterator](),
          },
          _value: null, _validity: {}, _message: '',
          setFormValue(value, state) {
            this._value = value;
            this._state = state;
          },
          setValidity(flags, message, anchor) {
            this._validity = flags || {};
            this._message = message || '';
            this._anchor = anchor || null;
          },
          get validity() {
            const f = this._validity;
            const valid = !Object.values(f).some(Boolean);
            return Object.assign({
              valueMissing: false, typeMismatch: false,
              patternMismatch: false, tooLong: false, tooShort: false,
              rangeUnderflow: false, rangeOverflow: false,
              stepMismatch: false, badInput: false, customError: false,
              valid,
            }, f, { valid });
          },
          get validationMessage() { return this._message; },
          get willValidate() { return true; },
          checkValidity() { return this.validity.valid; },
          reportValidity() { return this.validity.valid; },
        };
        for (const prop of ariaProps.concat(['role'])) {
          Object.defineProperty(internals, prop, {
            get: () => el[prop],
            set: (v) => { el[prop] = v; },
            configurable: true, enumerable: true,
          });
        }
        this.__plutoInternals = internals;
        return internals;
      });
      def(G, 'ElementInternals', illegal('ElementInternals'));
      def(G, 'CustomStateSet', illegal('CustomStateSet'));
    }
    if (NP) {
      def(NP, 'getRootNode', function (options) {
        let node = this;
        while (node.parentNode) node = node.parentNode;
        if (options && options.composed && node.host) {
          return node.host.getRootNode(options);
        }
        return node;
      });
    }

    // ---- dialog / details
    const Dialog = G.HTMLDialogElement;
    if (Dialog && Dialog.prototype) {
      const DP = Dialog.prototype;
      reflect2(DP, 'open', 'open');
      function reflect2(proto, prop, attr) {
        defGet(proto, prop, function () { return this.hasAttribute(attr); },
          function (v) {
            if (v) this.setAttribute(attr, '');
            else this.removeAttribute(attr);
          });
      }
      defGet(DP, 'returnValue', function () { return this.__plutoReturnValue || ''; },
        function (v) { this.__plutoReturnValue = String(v); });
      def(DP, 'show', function () {
        if (this.hasAttribute('open')) {
          throw new DOMException('Dialog is already open', 'InvalidStateError');
        }
        this.setAttribute('open', '');
      });
      def(DP, 'showModal', function () {
        if (this.hasAttribute('open')) {
          throw new DOMException('Dialog is already open', 'InvalidStateError');
        }
        this.setAttribute('open', '');
        this.__plutoModal = true;
        if (G.getComputedStyle(this).display === 'none') {
          this.style.display = 'block';
        }
      });
      def(DP, 'close', function (returnValue) {
        if (!this.hasAttribute('open')) return;
        if (returnValue !== undefined) this.returnValue = returnValue;
        this.removeAttribute('open');
        this.__plutoModal = false;
        this.dispatchEvent(new Event('close'));
      });
      def(DP, 'requestClose', function (returnValue) {
        const cancel = new Event('cancel', { cancelable: true });
        if (this.dispatchEvent(cancel)) this.close(returnValue);
      });
    }
    const Details = G.HTMLDetailsElement;
    if (Details && Details.prototype) {
      defGet(Details.prototype, 'open',
        function () { return this.hasAttribute('open'); },
        function (v) {
          const was = this.hasAttribute('open');
          if (v) this.setAttribute('open', '');
          else this.removeAttribute('open');
          if (was !== !!v) {
            const el = this;
            queueMicrotask(() => el.dispatchEvent(new Event('toggle')));
          }
        });
      defGet(Details.prototype, 'name',
        function () { return this.getAttribute('name') || ''; },
        function (v) { this.setAttribute('name', String(v)); });
    }
    // Native summary click toggles its details (capture phase
    // so page handlers still see the click).
    doc.addEventListener('click', (event) => {
      let node = event.target;
      while (node && node.tagName !== 'SUMMARY') node = node.parentElement;
      if (!node) return;
      const details = node.parentElement;
      if (!details || details.tagName !== 'DETAILS') return;
      if (event.defaultPrevented) return;
      details.open = !details.open;
    }, { capture: true, __pluto_internal: true });

    // ---- form / media element extras
    const Input = G.HTMLInputElement;
    if (Input && Input.prototype) {
      const IP = Input.prototype;
      defGet(IP, 'valueAsNumber', function () {
        const v = parseFloat(this.value);
        return isNaN(v) ? NaN : v;
      }, function (v) {
        this.value = isNaN(v) ? '' : String(v);
      });
      defGet(IP, 'valueAsDate', function () {
        if (!this.value) return null;
        const d = new Date(this.value);
        return isNaN(d) ? null : d;
      }, function (v) {
        this.value = v ? v.toISOString().slice(0, 10) : '';
      });
      const step = (el, n) => {
        const stepAttr = parseFloat(el.getAttribute('step')) || 1;
        const min = parseFloat(el.getAttribute('min'));
        const max = parseFloat(el.getAttribute('max'));
        let v = parseFloat(el.value);
        if (isNaN(v)) v = isNaN(min) ? 0 : min;
        v += stepAttr * n;
        if (!isNaN(min)) v = Math.max(min, v);
        if (!isNaN(max)) v = Math.min(max, v);
        el.value = String(v);
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      };
      def(IP, 'stepUp', function (n) { step(this, n === undefined ? 1 : n); });
      def(IP, 'stepDown', function (n) { step(this, -(n === undefined ? 1 : n)); });
      defGet(IP, 'files', function () {
        const list = this.__plutoFiles || [];
        list.item = (i) => list[i] ?? null;
        return list;
      });
      for (const prop of ['accept', 'alt', 'autocomplete', 'capture',
        'dirname', 'formAction', 'formEnctype', 'formMethod',
        'formNoValidate', 'formTarget', 'height', 'list', 'max',
        'maxLength', 'min', 'minLength', 'multiple', 'pattern',
        'placeholder', 'readOnly', 'required', 'size', 'src', 'step',
        'type', 'width']) {
        const attr = prop.toLowerCase();
        defGet(IP, prop, function () {
          const v = this.getAttribute(attr);
          if (['multiple', 'readOnly', 'required', 'formNoValidate'].includes(prop)) {
            return v !== null;
          }
          if (['maxLength', 'minLength', 'size', 'height', 'width'].includes(prop)) {
            return v === null ? -1 : parseInt(v, 10) || 0;
          }
          return v === null ? '' : v;
        }, function (v) { this.setAttribute(attr, String(v)); });
      }
    }
    const Img = G.HTMLImageElement;
    if (Img && Img.prototype) {
      def(Img.prototype, 'decode', function () {
        if (this.complete && this.naturalWidth > 0) return Promise.resolve();
        return new Promise((resolve, reject) => {
          this.addEventListener('load', () => resolve(), { once: true });
          this.addEventListener('error', () => reject(new DOMException(
            'Image failed to load', 'EncodingError')), { once: true });
        });
      });
      for (const prop of ['srcset', 'sizes', 'alt', 'crossOrigin',
        'referrerPolicy', 'fetchPriority', 'loading', 'decoding']) {
        const attr = prop.toLowerCase();
        defGet(Img.prototype, prop, function () {
          return this.getAttribute(attr) || '';
        }, function (v) { this.setAttribute(attr, String(v)); });
      }
    }
    for (const ctorName of ['HTMLScriptElement', 'HTMLLinkElement',
      'HTMLIFrameElement']) {
      const C = G[ctorName];
      if (C && C.prototype) {
        defGet(C.prototype, 'fetchPriority',
          function () { return this.getAttribute('fetchpriority') || 'auto'; },
          function (v) { this.setAttribute('fetchpriority', String(v)); });
      }
    }
    // Script/link type reflection: `s.type = 'module'`
    // must reach the attribute dynamic-script preparation
    // reads, or module scripts run classic and die on
    // import.meta (X, painting-pages corpus 2026-12-19).
    for (const ctorName of ['HTMLScriptElement', 'HTMLLinkElement']) {
      const C = G[ctorName];
      if (C && C.prototype) {
        // Direct define: defGet's `name in obj` guard sees
        // the inherited Element.prototype.type accessor
        // (input/button-shaped, null for script) and skips.
        try {
          Object.defineProperty(C.prototype, 'type', {
            get: function () { return this.getAttribute('type') || ''; },
            set: function (v) { this.setAttribute('type', String(v)); },
            configurable: true, enumerable: true,
          });
        } catch (e) { /* leave inherited */ }
      }
    }
    const Script = G.HTMLScriptElement;
    if (Script && Script.prototype) {
      for (const prop of ['async', 'defer', 'noModule']) {
        if (!(prop in Script.prototype)) {
          const attr = prop.toLowerCase();
          defGet(Script.prototype, prop,
            function () { return this.hasAttribute(attr); },
            function (v) {
              if (v) this.setAttribute(attr, '');
              else this.removeAttribute(attr);
            });
        }
      }
    }

    // Iframe surface reflection (Stage 1A; the tok-js
    // prelude mirrors this): sandbox/srcdoc/allow/
    // referrerPolicy reflect the content attributes and
    // never throw on read/write. Stage 4:
    // contentWindow is the child-process frame proxy
    // (null with no live frame); contentDocument stays
    // null even same-origin (sync cross-process access
    // deferred by decision — see frames.rs).
    const Iframe = G.HTMLIFrameElement;
    if (Iframe && Iframe.prototype) {
      for (const prop of ['srcdoc', 'allow']) {
        defGet(Iframe.prototype, prop,
          function () { return this.getAttribute(prop) || ''; },
          function (v) { this.setAttribute(prop, String(v)); });
      }
      const REFERRER_POLICIES = ['', 'no-referrer',
        'no-referrer-when-downgrade', 'same-origin', 'origin',
        'strict-origin', 'origin-when-cross-origin',
        'strict-origin-when-cross-origin', 'unsafe-url'];
      defGet(Iframe.prototype, 'referrerPolicy',
        function () {
          const lower = (this.getAttribute('referrerpolicy') || '')
            .toLowerCase();
          return REFERRER_POLICIES.includes(lower) ? lower : '';
        },
        function (v) { this.setAttribute('referrerpolicy', String(v)); });
      // sandbox is a DOMTokenList over the attribute:
      // identity-stable per element, live both ways.
      const sandboxLists = new WeakMap();
      defGet(Iframe.prototype, 'sandbox', function () {
        const el = this;
        let list = sandboxLists.get(el);
        if (list) return list;
        const tokens = () => {
          const raw = el.getAttribute('sandbox');
          return raw ? raw.split(/\s+/).filter((t) => t !== '') : [];
        };
        const write = (next) => el.setAttribute('sandbox', next.join(' '));
        const check = (token) => {
          token = String(token);
          if (token === '' || /\s/.test(token)) {
            throw new DOMException(
              'The token provided must not be empty or contain whitespace',
              'SyntaxError');
          }
          return token;
        };
        list = {
          contains(token) { return tokens().includes(String(token)); },
          add(...args) {
            const next = tokens();
            for (const arg of args) {
              const token = check(arg);
              if (!next.includes(token)) next.push(token);
            }
            write(next);
          },
          remove(...args) {
            const drop = args.map(check);
            write(tokens().filter((t) => !drop.includes(t)));
          },
          toggle(token, force) {
            token = check(token);
            const has = tokens().includes(token);
            const want = force === undefined ? !has : !!force;
            if (want && !has) list.add(token);
            if (!want && has) list.remove(token);
            return want;
          },
          item(index) {
            const all = tokens();
            return index >= 0 && index < all.length ? all[index] : null;
          },
          toString() { return tokens().join(' '); },
        };
        Object.defineProperties(list, {
          length: { enumerable: true, configurable: true,
            get() { return tokens().length; } },
          value: { enumerable: true, configurable: true,
            get() { return tokens().join(' '); },
            set(v) { el.setAttribute('sandbox', String(v)); } },
        });
        sandboxLists.set(el, list);
        return list;
      });
      const frameWindows = new WeakMap();
      defGet(Iframe.prototype, 'contentWindow', function () {
        let proxy = frameWindows.get(this);
        if (proxy) return proxy;
        // Connected iframe: browsing context exists
        // synchronously (initial about:blank), even
        // before the child frame spawns — Google's
        // ogs popover reaches for contentWindow
        // immediately on append.
        if (!this.isConnected) return null;
        if (!G.__pluto_frame_window_for) return null;
        proxy = G.__pluto_frame_window_for(this);
        if (!proxy) return null;
        if (proxy.__plutoFrameHandle && G.__pluto_frame_proxies) {
          const existing = G.__pluto_frame_proxies[proxy.__plutoFrameHandle];
          if (existing) proxy = existing;
          else G.__pluto_frame_proxies[proxy.__plutoFrameHandle] = proxy;
        }
        frameWindows.set(this, proxy);
        return proxy;
      });
      const frameDocuments = new WeakMap();
      defGet(Iframe.prototype, 'contentDocument', function () {
        // Initial about:blank document, synchronously
        // available same-origin (mirrors tok-js realm
        // document); cross-origin live frames stay null
        // in this engine.
        if (!this.isConnected) return null;
        if (G.__pluto_frame_same_origin &&
            !G.__pluto_frame_same_origin(this)) return null;
        let doc = frameDocuments.get(this);
        if (!doc) {
          const cw = this.contentWindow;
          doc = { defaultView: cw };
          Object.defineProperty(doc, Symbol.toStringTag,
            { value: 'HTMLDocument' });
          frameDocuments.set(this, doc);
        }
        return doc;
      });
    }
    const Canvas = G.HTMLCanvasElement;
    if (Canvas && Canvas.prototype) {
      def(Canvas.prototype, 'toBlob', function (callback, type, quality) {
        const url = this.toDataURL(type, quality);
        const comma = url.indexOf(',');
        const mime = /data:([^;,]+)/.exec(url);
        const bin = atob(url.slice(comma + 1));
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        queueMicrotask(() => callback(new Blob([bytes],
          { type: mime ? mime[1] : 'image/png' })));
      });
    }
    // URL reflection: href/src/action absolutize against base.
    const urlReflect = (ctorName, prop, attr) => {
      const C = G[ctorName];
      if (!C || !C.prototype) return;
      const existing = Object.getOwnPropertyDescriptor(C.prototype, prop);
      if (existing && existing.get && !existing.__pluto178) {
        // Host getter exists but returns the raw attribute
        // (probe: a.href === '/x'). Wrap it.
        const origGet = existing.get;
        const origSet = existing.set;
        try {
          Object.defineProperty(C.prototype, prop, {
            get() {
              const raw = this.getAttribute(attr);
              if (raw === null) {
                // form.action resolves the absent attribute
                // to the document URL (round R3).
                return prop === 'action'
                  ? (doc.baseURI || G.location.href) : '';
              }
              try { return new URL(raw, doc.baseURI).href; }
              catch (e) { return origGet.call(this); }
            },
            set(v) {
              if (origSet) origSet.call(this, String(v));
              else this.setAttribute(attr, String(v));
            },
            configurable: true, enumerable: true,
          });
        } catch (e) {}
        return;
      }
      defGet(C.prototype, prop, function () {
        const raw = this.getAttribute(attr);
        if (raw === null) {
          return prop === 'action'
            ? (doc.baseURI || G.location.href) : '';
        }
        try { return new URL(raw, doc.baseURI).href; }
        catch (e) { return raw; }
      }, function (v) { this.setAttribute(attr, String(v)); });
    };
    urlReflect('HTMLAnchorElement', 'href', 'href');
    urlReflect('HTMLAreaElement', 'href', 'href');
    urlReflect('HTMLLinkElement', 'href', 'href');
    urlReflect('HTMLImageElement', 'src', 'src');
    urlReflect('HTMLScriptElement', 'src', 'src');
    urlReflect('HTMLIFrameElement', 'src', 'src');
    urlReflect('HTMLFormElement', 'action', 'action');
    urlReflect('HTMLSourceElement', 'src', 'src');
    urlReflect('HTMLVideoElement', 'src', 'src');
    urlReflect('HTMLAudioElement', 'src', 'src');
    urlReflect('HTMLEmbedElement', 'src', 'src');
    urlReflect('HTMLTrackElement', 'src', 'src');
    urlReflect('HTMLInputElement', 'src', 'src');

    // ---- WAAPI: animation_family.js (round R8, installed
    // after selection_family.js in api178.rs) owns
    // Animation/KeyframeEffect/timelines/Element.animate/
    // getAnimations/document.timeline, capturing the
    // native Element.prototype.animate/getAnimations for
    // host forwarding. The record-178 completion wrapper
    // that used to live here is gone.

    // IntersectionObserver options surface (root/rootMargin/
    // thresholds were undefined in the probe).
    if (typeof G.IntersectionObserver !== 'undefined' &&
        !G.IntersectionObserver.__pluto178) {
      const OrigIO = G.IntersectionObserver;
      const Wrapped = function (callback, options) {
        const self = new OrigIO(callback, options);
        const o = options || {};
        // Define own properties, never assign: css_obs_family
        // installs getter-only root/rootMargin/thresholds
        // accessors on the prototype, so `self.root = ...`
        // throws "no setter for property" in strict mode and
        // killed DuckDuckGo's Next.js app (painting-pages
        // corpus, 2026-12-19). Own data properties shadow the
        // accessors with the constructor's actual options.
        const thresholds = o.threshold === undefined ? [0]
          : Array.isArray(o.threshold) ? o.threshold.slice()
          : [o.threshold];
        thresholds.sort(function (a, b) { return a - b; });
        const own = {
          root: o.root || null,
          rootMargin: o.rootMargin || '0px 0px 0px 0px',
          scrollMargin: o.scrollMargin || '0px 0px 0px 0px',
          thresholds: Object.freeze(thresholds.filter(
            function (t, i) { return i === 0 || t !== thresholds[i - 1]; })),
        };
        for (const name of Object.keys(own)) {
          try {
            Object.defineProperty(self, name,
              { value: own[name], enumerable: true, configurable: true });
          } catch (e) { /* accessor already answers correctly */ }
        }
        return self;
      };
      Wrapped.prototype = OrigIO.prototype;
      // Host prototype methods resolve __pluto_* helpers via
      // the global constructor; inherit them.
      Object.setPrototypeOf(Wrapped, OrigIO);
      Wrapped.__pluto178 = true;
      G.IntersectionObserver = Wrapped;
    }

    // Record 180 (YouTube): `Window` did not exist;
    // webcomponents-all threw "Window is not defined" once
    // CharacterData landed. Real chain: window instanceof
    // Window, Window.prototype -> EventTarget.prototype, and
    // the previous global prototype stays reachable below it.
    if (!('Window' in G)) {
      const WindowCtor = illegal('Window');
      const prevProto = Object.getPrototypeOf(G);
      const winProto = Object.create(
        G.EventTarget ? G.EventTarget.prototype : prevProto);
      Object.defineProperty(winProto, Symbol.toStringTag,
        { value: 'Window', configurable: true });
      WindowCtor.prototype = winProto;
      try { Object.setPrototypeOf(G, winProto); } catch (e) {}
      def(G, 'Window', WindowCtor);
    }
    // Constructors sites feature-detect / instanceof against.
    def(G, 'SVGElement', illegal('SVGElement'));
    def(G, 'MathMLElement', illegal('MathMLElement'));
    def(G, 'HTMLCollection', illegal('HTMLCollection'));
    def(G, 'DOMTokenList', illegal('DOMTokenList'));
    def(G, 'NamedNodeMap', illegal('NamedNodeMap'));
    def(G, 'DocumentType', illegal('DocumentType'));
    def(G, 'CDATASection', illegal('CDATASection'));
    def(G, 'ProcessingInstruction', illegal('ProcessingInstruction'));
    def(G, 'Audio', function Audio(src) {
      const el = doc.createElement('audio');
      if (src) el.src = src;
      return el;
    });
    def(G, 'Option', function Option(text, value, defaultSelected, selected) {
      const el = doc.createElement('option');
      if (text !== undefined) el.textContent = String(text);
      if (value !== undefined) el.value = String(value);
      if (defaultSelected) el.setAttribute('selected', '');
      if (selected) el.selected = true;
      return el;
    });
    // element.children etc: childElementCount handled above.
    if (EP) {
      defGet(EP, 'assignedSlot', function () {
        const name = this.getAttribute && this.getAttribute('slot');
        const parent = this.parentElement;
        if (!parent || !parent.shadowRoot) return null;
        const slots = parent.shadowRoot.querySelectorAll('slot');
        for (const slot of slots) {
          if ((slot.getAttribute('name') || '') === (name || '')) return slot;
        }
        return null;
      });
    }
  };
  if (realm === 'page') {
    G.__pluto_install_page178 = installPage178;
    installPage178();
  }


  // ------------------------------------------- REST round R1 shape
  // Symbol.toStringTag on prototypes, illegal constructors for
  // host-created interfaces, subclass-correct constructor wraps
  // (factory constructors return objects whose prototype must
  // become the subclass prototype), and the reader/controller
  // globals. Runs last so it wraps the final constructors.
  {
    const tag = (name) => {
      const ctor = G[name];
      if (!ctor || !ctor.prototype) return;
      try {
        Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
          value: name, configurable: true,
        });
      } catch (e) {}
    };
    for (const name of [
      'Headers', 'Request', 'Response', 'URL', 'URLSearchParams',
      'FormData', 'Blob', 'File', 'FileReader', 'AbortController',
      'AbortSignal', 'XMLHttpRequest', 'XMLHttpRequestUpload',
      'WebSocket', 'EventSource', 'ReadableStream', 'WritableStream',
      'TransformStream', 'TextEncoder', 'TextDecoder', 'Crypto',
      'SubtleCrypto', 'CryptoKey', 'ByteLengthQueuingStrategy',
      'CountQueuingStrategy', 'TextEncoderStream', 'TextDecoderStream',
      'WritableStreamDefaultWriter', 'ReadableStreamDefaultReader',
    ]) tag(name);

    if (typeof G.ReadableStreamDefaultReader === 'undefined') {
      G.ReadableStreamDefaultReader = class ReadableStreamDefaultReader {
        constructor(stream) {
          if (!stream || typeof stream.getReader !== 'function') {
            throw new TypeError(
              'ReadableStreamDefaultReader: argument must be a ReadableStream');
          }
          const reader = stream.getReader();
          Object.setPrototypeOf(reader, new.target.prototype);
          return reader;
        }
      };
      tag('ReadableStreamDefaultReader');
      const proto = G.ReadableStream && G.ReadableStream.prototype;
      if (proto && typeof proto.getReader === 'function' && !proto.__plutoReaderWrap) {
        const origGetReader = proto.getReader;
        Object.defineProperty(proto, 'getReader', {
          value: function (options) {
            if (options && options.mode === 'byob') {
              throw new TypeError('BYOB readers are not supported');
            }
            const reader = origGetReader.call(this, options);
            Object.setPrototypeOf(reader, G.ReadableStreamDefaultReader.prototype);
            return reader;
          },
          writable: true, configurable: true,
        });
        proto.__plutoReaderWrap = true;
      }
    }
    def(G, 'ReadableStreamDefaultController',
      illegal('ReadableStreamDefaultController'));
    if (typeof G.XMLHttpRequestUpload === 'undefined' &&
        typeof G.XMLHttpRequest !== 'undefined') {
      try {
        const uploadProto = Object.getPrototypeOf(new G.XMLHttpRequest().upload);
        const Upload = illegal('XMLHttpRequestUpload');
        Upload.prototype = uploadProto;
        Object.defineProperty(uploadProto, 'constructor', {
          value: Upload, writable: true, configurable: true,
        });
        G.XMLHttpRequestUpload = Upload;
        tag('XMLHttpRequestUpload');
      } catch (e) {}
    }
    if (typeof G.AbortSignal !== 'undefined' && !G.AbortSignal.__plutoIllegal) {
      const OrigSignal = G.AbortSignal;
      const Signal = function AbortSignal() {
        throw new TypeError('Illegal constructor');
      };
      Signal.prototype = OrigSignal.prototype;
      try {
        Object.defineProperty(OrigSignal.prototype, 'constructor', {
          value: Signal, writable: true, configurable: true,
        });
      } catch (e) {}
      for (const name of ['abort', 'timeout', 'any']) {
        if (OrigSignal[name]) Signal[name] = OrigSignal[name];
      }
      Signal.__plutoIllegal = true;
      G.AbortSignal = Signal;
    }
    const wrapCtor = (name) => {
      const orig = G[name];
      if (typeof orig !== 'function' || orig.__plutoRestWrap) return;
      const Wrapped = function (...args) {
        if (!new.target) {
          throw new TypeError(name + ' constructor requires new');
        }
        const self = new orig(...args);
        if (self && (typeof self === 'object' || typeof self === 'function') &&
            new.target !== Wrapped && new.target.prototype) {
          Object.setPrototypeOf(self, new.target.prototype);
        }
        return self;
      };
      Wrapped.prototype = orig.prototype;
      Object.setPrototypeOf(Wrapped, orig);
      try {
        Object.defineProperty(orig.prototype, 'constructor', {
          value: Wrapped, writable: true, configurable: true,
        });
      } catch (e) {}
      try {
        Object.defineProperty(G, name, {
          value: Wrapped, writable: true, enumerable: false, configurable: true,
        });
      } catch (e) { G[name] = Wrapped; }
      try {
        Object.defineProperty(Wrapped, 'name', { value: name, configurable: true });
        Object.defineProperty(Wrapped, 'length', { value: orig.length, configurable: true });
      } catch (e) {}
      Wrapped.__plutoRestWrap = true;
    };
    for (const name of [
      'Headers', 'Request', 'Response', 'URL', 'URLSearchParams',
      'FormData', 'Blob', 'File', 'FileReader', 'XMLHttpRequest',
      'WebSocket', 'EventSource', 'ReadableStream', 'WritableStream',
      'TransformStream', 'TextEncoder', 'TextDecoder',
      'ByteLengthQueuingStrategy', 'CountQueuingStrategy',
      'TextEncoderStream', 'TextDecoderStream', 'AbortController',
    ]) wrapCtor(name);
    for (const name of [
      'Crypto', 'SubtleCrypto', 'CryptoKey', 'AbortSignal',
      'ReadableStreamDefaultReader', 'WritableStreamDefaultWriter',
      'XMLHttpRequestUpload', 'ReadableStreamDefaultController',
      'WritableStreamDefaultController', 'TransformStreamDefaultController',
    ]) {
      if (typeof G[name] === 'function') {
        try {
          Object.defineProperty(G, name, {
            value: G[name], writable: true, enumerable: false, configurable: true,
          });
        } catch (e) {}
      }
    }
    if (typeof G.fetch === 'function') {
      try {
        Object.defineProperty(G.fetch, 'name', { value: 'fetch', configurable: true });
        Object.defineProperty(G.fetch, 'length', { value: 1, configurable: true });
      } catch (e) {}
    }
    if (typeof G.CryptoKey === 'function') {
      try {
        Object.defineProperty(G.CryptoKey, 'length', { value: 0, configurable: true });
      } catch (e) {}
    }
    if (typeof G.WebSocket !== 'undefined' &&
        !G.WebSocket.prototype.__plutoBuffered) {
      const amounts = new WeakMap();
      const origSend = G.WebSocket.prototype.send;
      Object.defineProperties(G.WebSocket.prototype, {
        bufferedAmount: { get: function () {
          return amounts.get(this) || 0;
        }, enumerable: true, configurable: true },
        send: { value: function (data) {
          let size = 0;
          if (typeof data === 'string') size = new TextEncoder().encode(data).length;
          else if (data instanceof Blob) size = data.size;
          else if (data && typeof data.byteLength === 'number') size = data.byteLength;
          const out = origSend.call(this, data);
          amounts.set(this, (amounts.get(this) || 0) + size);
          const self = this;
          queueMicrotask(() => {
            amounts.set(self, Math.max(0, (amounts.get(self) || 0) - size));
          });
          return out;
        }, writable: true, configurable: true },
      });
      G.WebSocket.prototype.__plutoBuffered = true;
    }
    // WebIDL descriptor shape: methods writable/non-enumerable/
    // configurable, accessors enumerable/configurable, constants
    // enumerable/read-only, constructor prototype read-only.
    const constants = {
      XMLHttpRequest: ['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'],
      WebSocket: ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED'],
      EventSource: ['CONNECTING', 'OPEN', 'CLOSED'],
      FileReader: ['EMPTY', 'LOADING', 'DONE'],
    };
    for (const name of [
      'Headers', 'Request', 'Response', 'URL', 'URLSearchParams',
      'FormData', 'Blob', 'File', 'FileReader', 'AbortController',
      'AbortSignal', 'XMLHttpRequest', 'XMLHttpRequestUpload',
      'WebSocket', 'EventSource', 'ReadableStream', 'WritableStream',
      'TransformStream', 'TextEncoder', 'TextDecoder', 'Crypto',
      'SubtleCrypto', 'CryptoKey', 'ReadableStreamDefaultReader',
      'WritableStreamDefaultWriter', 'CountQueuingStrategy',
      'ByteLengthQueuingStrategy', 'TextEncoderStream',
      'TextDecoderStream',
    ]) {
      const ctor = G[name];
      if (typeof ctor !== 'function' || !ctor.prototype) continue;
      const proto = ctor.prototype;
      for (const key of Object.getOwnPropertyNames(proto)) {
        if (key === 'constructor') continue;
        const d = Object.getOwnPropertyDescriptor(proto, key);
        if (!d) continue;
        try {
          if ((constants[name] || []).includes(key)) {
            Object.defineProperty(proto, key, {
              value: d.value, writable: false, enumerable: true, configurable: false,
            });
          } else if (d.get || d.set) {
            Object.defineProperty(proto, key, {
              get: d.get, set: d.set, enumerable: true, configurable: true,
            });
          } else {
            Object.defineProperty(proto, key, {
              value: d.value, writable: true, enumerable: false, configurable: true,
            });
          }
        } catch (e) {}
      }
      try {
        Object.defineProperty(ctor, 'prototype', {
          value: proto, writable: false, enumerable: false, configurable: false,
        });
      } catch (e) {}
    }
  }

  // ---------------------------------- worker / SW realm extras
  if (realm !== 'page') {
    def(G, 'isSecureContext', G.isSecureContext);
    if (G.navigator) {
      defGet(G.navigator, 'cookieEnabled', () => true);
      defGet(G.navigator, 'maxTouchPoints', () => 0);
      defGet(G.navigator, 'doNotTrack', () => null);
    }
  }
})();
