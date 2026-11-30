//! Vendored Zotero pure-JS runtime bundle loader (`translator_vendor`).
//!
//! Discovers `core/vendor/zotero/` (containing Zotero's official pure-JS `utilities/`,
//! `translate/src/rdf/`, and `zotero-schema/schema.json`) and assembles a single cached
//! (`OnceLock`) self-contained JavaScript bootstrap script evaluated inside QuickJS-NG.
//!
//! All vendored CommonJS modules are loaded inside a private scoped IIFE (`__znLoadModule`)
//! so `require`, `module`, `exports`, and `$rdf` never leak into translator global scope,
//! and zero Node.js / Bun / `jsdom` dependencies are required (`Zotero.isNode = false`).

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static VENDOR_CORE_BUNDLE_JS: OnceLock<Option<String>> = OnceLock::new();
static VENDOR_RDF_BUNDLE_JS: OnceLock<Option<String>> = OnceLock::new();

/// Candidate Zotero vendor root directories checked in priority order.
pub fn discover_vendor_root(hint: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(env_dir) = std::env::var("ZN_ZOTERO_VENDOR") {
        let p = PathBuf::from(env_dir.trim());
        if !p.as_os_str().is_empty() {
            candidates.push(p);
        }
    }

    if let Some(h) = hint {
        // If hint points to `.../translators`, check its parent first.
        if let Some(parent) = h.parent() {
            candidates.push(parent.to_path_buf());
        }
        candidates.push(h.to_path_buf());
    }

    // Repo-relative paths from crate manifest directory.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest.join("../../../core/vendor/zotero"));
    candidates.push(manifest.join("../../core/vendor/zotero"));

    // Cwd-relative fallbacks.
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("core/vendor/zotero"));
        candidates.push(cwd.join("vendor/zotero"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("core/vendor/zotero"));
        }
    }

    // Packaged executable-adjacent vendor folder.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("vendor/zotero"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("vendor/zotero"));
            }
        }
    }

    for cand in candidates {
        if is_valid_vendor_root(&cand) {
            return Some(cand);
        }
    }
    None
}

fn is_valid_vendor_root(root: &Path) -> bool {
    root.join("utilities/utilities.js").is_file()
        && root.join("utilities/utilities_item.js").is_file()
        && root.join("utilities/date.js").is_file()
        && root.join("zotero-schema/schema.json").is_file()
        && root.join("translate/src/rdf/init.js").is_file()
}

/// Returns the cached, pre-assembled pure-JS Zotero core utilities/schema bootstrap script
/// (excluding RDF, which is loaded lazily via [`vendor_rdf_bundle_js`]).
pub fn vendor_core_bundle_js(hint: Option<&Path>) -> Option<&'static str> {
    VENDOR_CORE_BUNDLE_JS
        .get_or_init(|| {
            let root = discover_vendor_root(hint)?;
            build_vendor_core_bundle(&root)
        })
        .as_deref()
}

/// Returns the cached, pre-assembled pure-JS Zotero AJAW RDF engine bootstrap script
/// (loaded lazily on first RDF translator or `Embedded Metadata` RDF handoff).
pub fn vendor_rdf_bundle_js(hint: Option<&Path>) -> Option<&'static str> {
    VENDOR_RDF_BUNDLE_JS
        .get_or_init(|| {
            let root = discover_vendor_root(hint)?;
            build_vendor_rdf_bundle(&root)
        })
        .as_deref()
}

fn read_text(root: &Path, rel: &str) -> Option<String> {
    let raw = std::fs::read_to_string(root.join(rel)).ok()?;
    Some(raw.trim_start_matches('\u{FEFF}').to_owned())
}

fn push_cjs_module(out: &mut String, id: &str, code: &str) {
    out.push_str("  __mods[");
    out.push_str(&serde_json::to_string(id).unwrap_or_else(|_| format!("\"{id}\"")));
    out.push_str("] = function(module, exports, require) {\n");
    out.push_str(code);
    out.push_str("\n  };\n");
}

fn push_json_module(out: &mut String, id: &str, json_text: &str) {
    out.push_str("  __mods[");
    out.push_str(&serde_json::to_string(id).unwrap_or_else(|_| format!("\"{id}\"")));
    out.push_str("] = function(module) { module.exports = ");
    out.push_str(json_text.trim());
    out.push_str("; };\n");
}

const CJS_LOADER_PRELUDE: &str = r#"  var __mods = Object.create(null);
  var __cache = Object.create(null);
  function __resolve(base, id) {
    if (!id.startsWith(".")) return id;
    var parts = base.split("/");
    parts.pop();
    var segs = id.split("/");
    for (var i = 0; i < segs.length; i++) {
      if (segs[i] === "." || segs[i] === "") continue;
      if (segs[i] === "..") parts.pop();
      else parts.push(segs[i]);
    }
    var joined = parts.join("/");
    if (__mods[joined]) return joined;
    if (__mods[joined + ".js"]) return joined + ".js";
    if (__mods[joined + ".json"]) return joined + ".json";
    return joined;
  }
  function __requireFrom(base) {
    return function(id) {
      var resolved = __resolve(base, id);
      if (!__mods[resolved]) {
        if (__mods[resolved + ".js"]) resolved = resolved + ".js";
        else if (__mods[resolved + ".json"]) resolved = resolved + ".json";
        else throw new Error("Vendor module not found: " + id + " (from " + base + ")");
      }
      if (__cache[resolved]) return __cache[resolved].exports;
      var mod = { exports: {} };
      __cache[resolved] = mod;
      __mods[resolved](mod, mod.exports, __requireFrom(resolved));
      return mod.exports;
    };
  }
  var __req = __requireFrom("root");
"#;

fn build_vendor_core_bundle(root: &Path) -> Option<String> {
    let xregexp_all = read_text(root, "utilities/xregexp-all.js")?;
    let xregexp_unicode = read_text(root, "utilities/xregexp-unicode-zotero.js")?;
    let date_js = read_text(root, "utilities/date.js")?;
    let date_formats = read_text(root, "utilities/resource/dateFormats.json")?;
    let openurl_js = read_text(root, "utilities/openurl.js")?;
    let schema_js = read_text(root, "utilities/schema.js")?;
    let schema_json = read_text(root, "zotero-schema/schema.json")?;
    let cached_types_js = read_text(root, "utilities/cachedTypes.js")?;
    let type_schema_data = read_text(root, "utilities/resource/zoteroTypeSchemaData.js")?;
    let utilities_js = read_text(root, "utilities/utilities.js")?;
    let utilities_item_js = read_text(root, "utilities/utilities_item.js")?;

    let mut out = String::with_capacity(950_000);
    out.push_str("(function(global) {\n");
    out.push_str("  var Zotero = global.Zotero;\n");
    out.push_str("  if (!Zotero) return;\n");
    out.push_str(CJS_LOADER_PRELUDE);

    // Register all vendored Zotero utility & schema modules
    push_cjs_module(&mut out, "utilities/xregexp-all.js", &xregexp_all);
    push_cjs_module(&mut out, "utilities/xregexp-unicode-zotero.js", &xregexp_unicode);
    push_cjs_module(&mut out, "utilities/date.js", &date_js);
    push_json_module(&mut out, "utilities/resource/dateFormats.json", &date_formats);
    push_cjs_module(&mut out, "utilities/openurl.js", &openurl_js);
    push_cjs_module(&mut out, "utilities/schema.js", &schema_js);
    push_json_module(&mut out, "zotero-schema/schema.json", &schema_json);
    push_cjs_module(&mut out, "utilities/cachedTypes.js", &cached_types_js);
    push_cjs_module(
        &mut out,
        "utilities/resource/zoteroTypeSchemaData.js",
        &type_schema_data,
    );
    push_cjs_module(&mut out, "utilities/utilities.js", &utilities_js);
    push_cjs_module(&mut out, "utilities/utilities_item.js", &utilities_item_js);

    // Boot and wire all official Zotero objects onto `global.Zotero` and `global.ZU`
    out.push_str(
        r#"
  // Preserve host-wired HTTP & translate helpers from the Rust prelude
  var hostZU = global.ZU || {};
  var hostDoGet = hostZU.doGet;
  var hostDoPost = hostZU.doPost;
  var hostHttpGet = hostZU.httpGet;
  var hostHttpPost = hostZU.httpPost;
  var hostProcessDocuments = hostZU.processDocuments;
  var hostRequest = hostZU.request;
  var hostRequestText = hostZU.requestText;
  var hostRequestJSON = hostZU.requestJSON;
  var hostRequestDocument = hostZU.requestDocument;
  var hostTranslate = hostZU.Translate;
  var hostWeb = hostZU.Web;

  Zotero.isNode = false;
  Zotero.isFx = false;
  Zotero.isIE = false;
  Zotero.isBookmarklet = false;
  Zotero.isServer = true;
  Zotero.locale = Zotero.locale || "en-US";
  Zotero.version = Zotero.version || "5.0.97";
  Zotero.logError = Zotero.logError || function(e) { Zotero.debug(e && e.message ? e.message : String(e)); };
  Zotero.Translate = Zotero.Translate || {};
  Zotero.Translate.IO = Zotero.Translate.IO || {};

  // Preferences (match Zotero client defaults used by official translator testCases)
  if (!Zotero.Prefs) {
    var __prefs = Object.create(null);
    __prefs.capitalizeTitles = false;
    __prefs.downloadAssociatedFiles = false;
    __prefs.automaticSnapshots = false;
    Zotero.Prefs = {
      get: function(k) { return __prefs[k]; },
      set: function(k, v) { __prefs[k] = v; },
      clear: function(k) { delete __prefs[k]; }
    };
  }

  // 1. XRegExp + Zotero Unicode extensions
  var XRegExpMod = __req("utilities/xregexp-all.js");
  Zotero.Utilities.XRegExp = XRegExpMod;
  var addZoteroUnicode = __req("utilities/xregexp-unicode-zotero.js");
  if (typeof addZoteroUnicode === "function") {
    addZoteroUnicode(XRegExpMod);
  }

  // 2. Date + dateFormats.json
  var DateMod = __req("utilities/date.js");
  var dateFormatsData = __req("utilities/resource/dateFormats.json");
  Zotero.Date = DateMod;
  Zotero.Date.init(dateFormatsData);

  // 3. OpenURL
  Zotero.OpenURL = __req("utilities/openurl.js");

  // 4. Schema + schema.json
  var SchemaMod = __req("utilities/schema.js");
  var schemaRaw = __req("zotero-schema/schema.json");
  Zotero.Schema = SchemaMod;
  Zotero.Schema.init(schemaRaw);
  Zotero.Schema._raw = schemaRaw;

  // 5. Official Utilities + Utilities.Item
  var UtilitiesMod = __req("utilities/utilities.js");
  var UtilitiesItemMod = __req("utilities/utilities_item.js");
  var mergedZU = Object.assign({}, UtilitiesMod, {
    XRegExp: XRegExpMod,
    Item: UtilitiesItemMod,
    // Methods forwarded by Zotero.Utilities.Translate in sandboxed translators
    formatDate: Zotero.Date.formatDate.bind(Zotero.Date),
    strToDate: Zotero.Date.strToDate.bind(Zotero.Date),
    strToISO: Zotero.Date.strToISO.bind(Zotero.Date),
    createContextObject: Zotero.OpenURL.createContextObject.bind(Zotero.OpenURL),
    parseContextObject: Zotero.OpenURL.parseContextObject.bind(Zotero.OpenURL),
    itemTypeExists: UtilitiesItemMod.itemTypeExists.bind(UtilitiesItemMod),
    itemToCSLJSON: UtilitiesItemMod.itemToCSLJSON.bind(UtilitiesItemMod),
    itemFromCSLJSON: UtilitiesItemMod.itemFromCSLJSON.bind(UtilitiesItemMod),
    itemToLegacyExportFormat: UtilitiesItemMod.itemToLegacyExportFormat.bind(UtilitiesItemMod),
    getVersion: function() { return Zotero.version; },
    urlToProxy: function(u) { return u; },
    urlToProper: function(u) { return u; },
    gatherElementsOnXPath: function(doc, parentNode, xpath, nsResolver) {
      var elmts = [];
      var it = doc.evaluate(xpath, parentNode, nsResolver || null, global.XPathResult.ANY_TYPE, null);
      var el = it.iterateNext();
      while (el) { elmts.push(el); el = it.iterateNext(); }
      return elmts;
    },
    getNodeString: function(doc, contextNode, xpath, nsResolver) {
      var elmts = mergedZU.gatherElementsOnXPath(doc, contextNode, xpath, nsResolver);
      var s = "";
      for (var i = 0; i < elmts.length; i++) s += elmts[i].nodeValue;
      return s;
    },
    getItemArray: function(doc, inHere, urlRe, rejectRe) {
      var availableItems = {};
      var urlRegexp = urlRe ? (urlRe.exec ? urlRe : new RegExp(urlRe, "i")) : null;
      var rejectRegexp = rejectRe ? (rejectRe.exec ? rejectRe : new RegExp(rejectRe, "i")) : null;
      if (!inHere) return availableItems;
      if (!inHere.length) inHere = [inHere];
      for (var j = 0; j < inHere.length; j++) {
        var links = inHere[j].getElementsByTagName("a");
        for (var i = 0; i < links.length; i++) {
          if (!urlRegexp || urlRegexp.test(links[i].href)) {
            var txt = "textContent" in links[i] ? links[i].textContent : links[i].innerText;
            if (txt) {
              txt = mergedZU.trimInternal(txt);
              if (!rejectRegexp || !rejectRegexp.test(txt)) {
                if (availableItems[links[i].href]) {
                  if (txt !== availableItems[links[i].href]) {
                    availableItems[links[i].href] += " " + txt;
                  }
                } else {
                  availableItems[links[i].href] = txt;
                }
              }
            }
          }
        }
      }
      return availableItems;
    },
    loadDocument: function(url, succeeded, failed) {
      return hostProcessDocuments([url], succeeded, null, failed);
    },
    // Host-wired HTTP & translator helpers
    HTTP: Zotero.HTTP,
    doGet: hostDoGet,
    doPost: hostDoPost,
    httpGet: hostHttpGet,
    httpPost: hostHttpPost,
    processDocuments: hostProcessDocuments,
    request: hostRequest,
    requestText: hostRequestText,
    requestJSON: hostRequestJSON,
    requestDocument: hostRequestDocument,
    Translate: hostTranslate,
    Web: hostWeb,
    resolveURL: hostZU.resolveURL
  });

  // Preserve cleanTags helper if not on official Utilities
  if (!mergedZU.cleanTags && hostZU.cleanTags) {
    mergedZU.cleanTags = hostZU.cleanTags;
  }

  Zotero.Utilities = mergedZU;
  global.ZU = mergedZU;
  if (global.ZW) {
    global.ZW.cleanAuthor = mergedZU.cleanAuthor.bind(mergedZU);
    global.ZW.strToISO = mergedZU.strToISO.bind(mergedZU);
    global.ZW.trimInternal = mergedZU.trimInternal.bind(mergedZU);
  }

  // 6. cachedTypes + zoteroTypeSchemaData.js (ItemTypes, ItemFields, CreatorTypes)
  var cachedTypes = __req("utilities/cachedTypes.js");
  Object.assign(Zotero, cachedTypes);
  var typeSchemaData = __req("utilities/resource/zoteroTypeSchemaData.js");
  Zotero.setTypeSchema(typeSchemaData);
  Zotero.__vendorLoaded = true;
})(globalThis);
"#,
    );

    Some(out)
}

fn build_vendor_rdf_bundle(root: &Path) -> Option<String> {
    let rdf_init = read_text(root, "translate/src/rdf/init.js")?;
    let rdf_uri = read_text(root, "translate/src/rdf/uri.js")?;
    let rdf_term = read_text(root, "translate/src/rdf/term.js")?;
    let rdf_identity = read_text(root, "translate/src/rdf/identity.js")?;
    let rdf_n3 = read_text(root, "translate/src/rdf/n3parser.js")?;
    let rdf_parser = read_text(root, "translate/src/rdf/rdfparser.js")?;
    let rdf_serialize = read_text(root, "translate/src/rdf/serialize.js")?;

    let mut out = String::with_capacity(180_000);
    out.push_str("(function(global) {\n");
    out.push_str("  var Zotero = global.Zotero;\n");
    out.push_str("  if (!Zotero || Zotero.__rdfVendorLoaded) return;\n");
    out.push_str(CJS_LOADER_PRELUDE);

    push_cjs_module(&mut out, "rdf/init.js", &rdf_init);
    push_cjs_module(&mut out, "rdf/uri.js", &rdf_uri);
    push_cjs_module(&mut out, "rdf/term.js", &rdf_term);
    push_cjs_module(&mut out, "rdf/identity.js", &rdf_identity);
    push_cjs_module(&mut out, "rdf/n3parser.js", &rdf_n3);
    push_cjs_module(&mut out, "rdf/rdfparser.js", &rdf_parser);
    push_cjs_module(&mut out, "rdf/serialize.js", &rdf_serialize);

    out.push_str(
        r#"
  Zotero.Translate = Zotero.Translate || {};
  Zotero.Translate.IO = Zotero.Translate.IO || {};

  // 7. AJAW RDF Engine + Zotero.Translate.IO._RDFSandbox
  var rdfAjaw = __req("rdf/init.js");
  // Keep $rdf non-enumerable on global so AJAW runtime methods can reference $rdf
  try {
    Object.defineProperty(global, "$rdf", {
      value: rdfAjaw,
      enumerable: false,
      configurable: true,
      writable: true
    });
  } catch (_) {}

  Zotero.RDF = Zotero.RDF || {};
  Zotero.RDF.AJAW = rdfAjaw;

  function _RDFSandbox(dataStore) {
    this._dataStore = dataStore;
    this._containerCounts = Object.create(null);
  }
  _RDFSandbox.prototype = {
    _getResource: function(about) {
      return (typeof about === "object" && about !== null) ? about : new rdfAjaw.Symbol(about);
    },
    serialize: function(dataMode) {
      var serializer = rdfAjaw.Serializer(this._dataStore);
      for (var prefix in this._dataStore.namespaces) {
        serializer.suggestPrefix(prefix, this._dataStore.namespaces[prefix]);
      }
      if (dataMode === "rdf/n3") {
        return serializer.statementsToN3(this._dataStore.statements);
      }
      return serializer.statementsToXML(this._dataStore.statements);
    },
    addStatement: function(about, relation, value, literal) {
      if (about === null || about === undefined) {
        throw new Error("about must be defined in Zotero.RDF.addStatement");
      }
      if (relation === null || relation === undefined) {
        throw new Error("relation must be defined in Zotero.RDF.addStatement");
      }
      if (value === null || value === undefined) {
        throw new Error("value must be defined in Zotero.RDF.addStatement");
      }
      if (literal) {
        value = value.toString().replace(/[\x00-\x08\x0B\x0C\x0E-\x1F]/g, "");
      } else {
        value = this._getResource(value);
      }
      this._dataStore.add(this._getResource(about), this._getResource(relation), value);
    },
    newResource: function() {
      return new rdfAjaw.BlankNode();
    },
    newContainer: function(type, about) {
      var rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
      var containerTypes = { bag: "Bag", seq: "Seq", alt: "Alt" };
      type = String(type).toLowerCase();
      if (!containerTypes[type]) {
        throw new Error("Invalid container type in Zotero.RDF.newContainer");
      }
      var res = this._getResource(about);
      this.addStatement(res, rdf + "type", rdf + containerTypes[type], false);
      this._containerCounts[res.toNT()] = 1;
      return res;
    },
    addContainerElement: function(about, element, literal) {
      var rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
      var res = this._getResource(about);
      var key = res.toNT();
      if (!this._containerCounts[key]) this._containerCounts[key] = 1;
      this._dataStore.add(res, new rdfAjaw.Symbol(rdf + "_" + (this._containerCounts[key]++)), element, literal);
    },
    getContainerElements: function(about) {
      var liPrefix = "http://www.w3.org/1999/02/22-rdf-syntax-ns#_";
      var res = this._getResource(about);
      var statements = this._dataStore.statementsMatching(res);
      var containerElements = [];
      for (var i = 0; i < statements.length; i++) {
        var st = statements[i];
        if (st.predicate.uri.substr(0, liPrefix.length) === liPrefix) {
          var number = st.predicate.uri.substr(liPrefix.length);
          var intNumber = parseInt(number, 10);
          if (number == intNumber.toString()) {
            containerElements[intNumber - 1] = (st.object.termType === "literal" ? st.object.toString() : st.object);
          }
        }
      }
      return containerElements;
    },
    addNamespace: function(prefix, uri) {
      this._dataStore.setPrefixForURI(prefix, uri);
    },
    getAllResources: function() {
      var out = [];
      for (var i in this._dataStore.subjectIndex) {
        out.push(this._dataStore.subjectIndex[i][0].subject);
      }
      return out;
    },
    getResourceURI: function(resource) {
      if (typeof resource === "string") return resource;
      if (resource.uri) return resource.uri;
      var rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
      var values = this.getStatementsMatching(resource, rdf + "value");
      if (values && values.length) return values[0][2];
      if (resource.toNT === undefined) throw new Error("Zotero.RDF: getResourceURI called on invalid resource");
      return resource.toNT();
    },
    getArcsIn: function(resource) {
      var statements = this._dataStore.objectIndex[this._dataStore.canon(this._getResource(resource))];
      if (!statements) return false;
      var out = [];
      for (var i = 0; i < statements.length; i++) out.push(statements[i].predicate.uri);
      return out;
    },
    getArcsOut: function(resource) {
      var statements = this._dataStore.subjectIndex[this._dataStore.canon(this._getResource(resource))];
      if (!statements) return false;
      var out = [];
      for (var i = 0; i < statements.length; i++) out.push(statements[i].predicate.uri);
      return out;
    },
    getSources: function(resource, property) {
      var statements = this._dataStore.statementsMatching(undefined, this._getResource(property), this._getResource(resource));
      if (!statements.length) return false;
      var out = [];
      for (var i = 0; i < statements.length; i++) out.push(statements[i].subject);
      return out;
    },
    getTargets: function(resource, property) {
      var statements = this._dataStore.statementsMatching(this._getResource(resource), this._getResource(property));
      if (!statements.length) return false;
      var out = [];
      for (var i = 0; i < statements.length; i++) {
        out.push(statements[i].object.termType === "literal" ? statements[i].object.toString() : statements[i].object);
      }
      return out;
    },
    getStatementsMatching: function(subj, pred, obj, objLiteral, justOne) {
      var statements = this._dataStore.statementsMatching(
        (subj ? this._getResource(subj) : undefined),
        (pred ? this._getResource(pred) : undefined),
        (obj ? (objLiteral ? objLiteral : this._getResource(obj)) : undefined),
        undefined,
        justOne
      );
      if (!statements.length) return false;
      var out = [];
      for (var i = 0; i < statements.length; i++) {
        out.push([
          statements[i].subject,
          statements[i].predicate,
          (statements[i].object.termType === "literal" ? statements[i].object.toString() : statements[i].object)
        ]);
      }
      return out;
    }
  };
  Zotero.Translate.IO._RDFSandbox = _RDFSandbox;
  Zotero.__rdfVendorLoaded = true;
})(globalThis);
"#,
    );

    Some(out)
}
