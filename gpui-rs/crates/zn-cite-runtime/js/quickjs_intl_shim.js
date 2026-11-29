// Desktop (QuickJS) only: Unicode collation for citeproc-js sorting.
// QuickJS has no ICU, so String.prototype.localeCompare compares UTF-16 code units and Intl is
// missing. This replaces localeCompare and adds a minimal Intl.Collator, both backed by the
// native ICU4X collator (__znCollatorNew / __znCollatorCompare, see src/collation.rs). The
// browser edition never loads this file: it uses the page's own Intl.
(function() {
    "use strict";
    var g = globalThis;
    var newCollator = g.__znCollatorNew;
    var nativeCompare = g.__znCollatorCompare;
    delete g.__znCollatorNew;
    delete g.__znCollatorCompare;
    if (typeof newCollator !== "function" || typeof nativeCompare !== "function") {
        return;
    }

    var SENSITIVITIES = { base: 1, accent: 1, "case": 1, variant: 1 };
    var CASE_FIRST = { upper: 1, lower: 1, "false": 1 };
    var ids = Object.create(null);

    function wellFormed(s) {
        s = String(s);
        return typeof s.toWellFormed === "function" ? s.toWellFormed() : s;
    }

    function firstLocale(locales) {
        if (locales === undefined || locales === null) return "";
        if (typeof locales === "string") return locales;
        if (typeof locales.length === "number") {
            return locales.length > 0 ? String(locales[0]) : "";
        }
        return String(locales);
    }

    function resolve(locales, options) {
        var locale = firstLocale(locales);
        var o = (options === undefined || options === null) ? {} : Object(options);
        var sensitivity = o.sensitivity === undefined ? "variant" : String(o.sensitivity);
        if (!SENSITIVITIES[sensitivity]) {
            throw new RangeError("Value " + sensitivity + " out of range for Intl.Collator options property sensitivity");
        }
        var numeric = o.numeric === undefined ? "" : (o.numeric ? "true" : "false");
        var ignorePunctuation = !!o.ignorePunctuation;
        var caseFirst = o.caseFirst === undefined ? "" : String(o.caseFirst);
        if (caseFirst && !CASE_FIRST[caseFirst]) {
            throw new RangeError("Value " + caseFirst + " out of range for Intl.Collator options property caseFirst");
        }
        var key = locale + "\0" + sensitivity + "\0" + numeric + "\0" + ignorePunctuation + "\0" + caseFirst;
        var id = ids[key];
        if (id === undefined) {
            id = newCollator(locale, sensitivity, numeric, ignorePunctuation, caseFirst);
            ids[key] = id;
        }
        if (id < 0) {
            throw new RangeError("Incorrect locale information provided");
        }
        return {
            id: id,
            locale: locale || "en-US",
            sensitivity: sensitivity,
            numeric: numeric === "true",
            ignorePunctuation: ignorePunctuation,
            caseFirst: caseFirst || "false",
        };
    }

    Object.defineProperty(String.prototype, "localeCompare", {
        value: function localeCompare(that, locales, options) {
            if (this === undefined || this === null) {
                throw new TypeError("String.prototype.localeCompare called on null or undefined");
            }
            var r = resolve(locales, options);
            return nativeCompare(r.id, wellFormed(this), wellFormed(that));
        },
        writable: true,
        enumerable: false,
        configurable: true,
    });

    if (typeof g.Intl === "object" && g.Intl !== null && typeof g.Intl.Collator === "function") {
        return;
    }

    function Collator(locales, options) {
        if (!(this instanceof Collator)) {
            return new Collator(locales, options);
        }
        var r = resolve(locales, options);
        Object.defineProperty(this, "__znResolved", { value: r });
        Object.defineProperty(this, "compare", {
            value: function(a, b) {
                return nativeCompare(r.id, wellFormed(a), wellFormed(b));
            },
        });
    }
    Collator.prototype.resolvedOptions = function() {
        var r = this.__znResolved;
        return {
            locale: r.locale,
            usage: "sort",
            sensitivity: r.sensitivity,
            ignorePunctuation: r.ignorePunctuation,
            collation: "default",
            numeric: r.numeric,
            caseFirst: r.caseFirst,
        };
    };
    Collator.supportedLocalesOf = function(locales) {
        if (locales === undefined || locales === null) return [];
        var list = typeof locales === "string" ? [locales] : Array.prototype.slice.call(locales);
        return list.map(String);
    };

    if (typeof g.Intl !== "object" || g.Intl === null) {
        Object.defineProperty(g, "Intl", { value: {}, writable: true, configurable: true });
    }
    Object.defineProperty(g.Intl, "Collator", { value: Collator, writable: true, configurable: true });
})();
