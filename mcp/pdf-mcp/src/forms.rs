//! Port of server-pdf's `probeFormFields` (`getFieldObjects`,
//! `extractFormSchema`, `extractFormFieldInfo`), reproducing the pdf.js
//! annotation/field semantics it depends on.

use crate::json::{js_round, put};
use crate::pdf::{pdf_string, Dict, Doc, Obj, ReadAt};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub struct FieldInfo {
    pub name: String,
    pub ty: String,
    pub page: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub label: Option<String>,
    pub export_value: Option<String>,
    pub options: Option<Vec<String>>,
}

pub struct Probe {
    /// `{type:"object", properties:{...}}`
    pub schema: Option<Value>,
    pub fields: Vec<FieldInfo>,
}

impl FieldInfo {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        put(&mut m, "name", self.name.as_str());
        put(&mut m, "type", self.ty.as_str());
        put(&mut m, "page", self.page);
        put(&mut m, "x", self.x);
        put(&mut m, "y", self.y);
        put(&mut m, "width", self.width);
        put(&mut m, "height", self.height);
        if let Some(l) = &self.label {
            put(&mut m, "label", l.as_str());
        }
        if let Some(e) = &self.export_value {
            put(&mut m, "exportValue", e.as_str());
        }
        if let Some(o) = &self.options {
            put(
                &mut m,
                "options",
                o.iter()
                    .map(|s| Value::String(s.clone()))
                    .collect::<Vec<_>>(),
            );
        }
        Value::Object(m)
    }
}

// Limits for hostile files: arrays and strings shared by many objects multiply.
const MAX_ANNOTS: usize = 20_000;
const MAX_OPTIONS: usize = 200_000;
const MAX_STRING: usize = 16 * 1024;
const MAX_NAME: usize = 4096;

const READONLY: u32 = 1;
const RADIO: u32 = 1 << 15;
const PUSHBUTTON: u32 = 1 << 16;
const COMBO: u32 = 1 << 17;

#[derive(Clone)]
enum FV {
    Null,
    Str(String),
    Arr(Vec<String>),
}

fn capped(b: &[u8]) -> String {
    pdf_string(&b[..b.len().min(MAX_STRING)])
}

fn decode_form_value(o: Option<&Obj>) -> FV {
    match o {
        Some(Obj::Arr(a)) => FV::Arr(
            a.iter()
                .filter_map(|x| match x {
                    Obj::Str(s) => Some(capped(s)),
                    _ => None,
                })
                .collect(),
        ),
        Some(Obj::Name(n)) => FV::Str(capped(n)),
        Some(Obj::Str(s)) => FV::Str(capped(s)),
        _ => FV::Null,
    }
}

fn str_of(o: Option<&Obj>) -> String {
    match o {
        Some(Obj::Str(s)) => capped(s),
        _ => String::new(),
    }
}

/// Widget/field data as pdf.js computes it (only the parts the server reads).
struct Ann {
    is_widget: bool,
    kind: Kind,
    field_name: String,
    field_type: Option<String>,
    rect: [f64; 4],
    alt_text: String,
    radio: bool,
    button_value: Option<String>,
    options: Vec<Option<String>>,
    read_only: bool,
    checkbox: bool,
    pushbutton: bool,
    combo: bool,
    kid_ids: bool,
    /// AnnotationFactory.create rejected (pdf.js threw while constructing).
    failed: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Text,
    Button,
    Choice,
    Sig,
    OtherWidget,
    NotWidget,
}

struct FieldObj {
    ty: String,
    editable: Option<bool>,
    export_values: Option<String>,
    items: Vec<Option<String>>,
}

struct Ctx<'a> {
    doc: &'a mut Doc,
    orphans: HashMap<(u32, u32), (u32, u32)>,
    acro_da: Option<Vec<u8>>,
    /// remaining MAX_ANNOTS / MAX_OPTIONS; running out abandons the probe
    annots_left: usize,
    options_left: usize,
}

impl<'a> Ctx<'a> {
    /// Dict with an orphan-field Parent patched in (pdf.js mutates the dict).
    fn patched(&self, r: Option<(u32, u32)>, d: Rc<Dict>) -> Rc<Dict> {
        if let Some(r) = r {
            if let Some(p) = self.orphans.get(&r) {
                let mut nd = (*d).clone();
                nd.set("Parent", Obj::Ref(p.0, p.1));
                return Rc::new(nd);
            }
        }
        d
    }

    fn inheritable(
        &mut self,
        d: &Rc<Dict>,
        self_ref: Option<(u32, u32)>,
        key: &str,
        get_array: bool,
    ) -> Option<Obj> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut cur = d.clone();
        let mut cur_ref = self_ref.map(|r| r.0);
        for _ in 0..1000 {
            if let Some(id) = cur_ref {
                if !visited.insert(id) {
                    return None;
                }
            }
            let v = if get_array {
                self.doc.get_array(&cur, key)
            } else {
                self.doc.get(&cur, key)
            };
            if v.is_some() {
                return v;
            }
            let raw = cur.get_raw("Parent").cloned();
            match raw {
                Some(Obj::Ref(n, g)) => {
                    let o = self.doc.fetch(n, g);
                    match o.as_dict() {
                        Some(pd) if o.is_dict() => {
                            cur = pd.clone();
                            cur_ref = Some(n);
                        }
                        _ => return None,
                    }
                }
                Some(Obj::Dict(pd)) => {
                    cur = pd;
                    cur_ref = None;
                }
                _ => return None,
            }
        }
        None
    }

    fn construct_field_name(&mut self, d: &Rc<Dict>, self_ref: Option<(u32, u32)>) -> String {
        if !d.has("T") && !d.has("Parent") {
            return String::new();
        }
        if !d.has("Parent") {
            let t = self.doc.get(d, "T");
            return str_of(t.as_ref());
        }
        let mut parts: Vec<String> = Vec::new();
        if d.has("T") {
            let t = self.doc.get(d, "T");
            parts.insert(0, str_of(t.as_ref()));
        }
        let mut visited: HashSet<u32> = HashSet::new();
        if let Some(r) = self_ref {
            visited.insert(r.0);
        }
        let mut cur = d.clone();
        let mut levels = 0;
        while cur.has("Parent")
            && levels < 100
            && parts.iter().map(String::len).sum::<usize>() < MAX_NAME
        {
            levels += 1;
            let raw = cur.get_raw("Parent").cloned();
            let (next, id) = match raw {
                Some(Obj::Ref(n, g)) => (self.doc.fetch(n, g), Some(n)),
                Some(o) => (o, None),
                None => break,
            };
            let nd = match next {
                Obj::Dict(nd) => nd,
                _ => break,
            };
            if let Some(id) = id {
                if !visited.insert(id) {
                    break;
                }
            }
            if nd.has("T") {
                let t = self.doc.get(&nd, "T");
                parts.insert(0, str_of(t.as_ref()));
            }
            cur = nd;
        }
        parts.join(".")
    }

    /// AnnotationFactory.create + the constructor work the server depends on.
    fn create(&mut self, r: Option<(u32, u32)>, raw: Rc<Dict>, collect: bool) -> Ann {
        let e0 = self.doc.rt_errors;
        self.annots_left = self.annots_left.saturating_sub(1);
        let mut a = self.create_inner(r, raw, collect);
        if self.doc.rt_errors != e0 {
            a.failed = true;
        }
        a
    }

    fn create_inner(&mut self, r: Option<(u32, u32)>, raw: Rc<Dict>, collect: bool) -> Ann {
        let d = self.patched(r, raw);
        let subtype = match self.doc.get(&d, "Subtype") {
            Some(Obj::Name(n)) => Some(n),
            _ => None,
        };
        let mut a = Ann {
            is_widget: false,
            kind: Kind::NotWidget,
            field_name: String::new(),
            field_type: None,
            rect: [0.0; 4],
            alt_text: String::new(),
            radio: false,
            button_value: None,
            options: Vec::new(),
            read_only: false,
            checkbox: false,
            pushbutton: false,
            combo: false,
            kid_ids: false,
            failed: false,
        };
        if let Some(Obj::Arr(rc)) = self.doc.get_array(&d, "Rect") {
            if rc.len() == 4 && rc.iter().all(|x| matches!(x, Obj::Num(_))) {
                let v: Vec<f64> = rc.iter().map(|x| x.num().unwrap_or(0.0)).collect();
                a.rect = [
                    v[0].min(v[2]),
                    v[1].min(v[3]),
                    v[0].max(v[2]),
                    v[1].max(v[3]),
                ];
            }
        }
        if collect {
            if let Some(Obj::Arr(k)) = self.doc.get(&d, "Kids") {
                a.kid_ids = k.iter().any(|x| matches!(x, Obj::Ref(..)));
            }
            a.field_name = self.construct_field_name(&d, r);
        }
        if subtype.as_deref() != Some(b"Widget".as_slice()) {
            return a;
        }
        a.is_widget = true;
        if !collect {
            a.field_name = self.construct_field_name(&d, r);
        }
        let ft = match self.inheritable(&d, r, "FT", false) {
            Some(Obj::Name(n)) => Some(n),
            _ => None,
        };
        a.field_type = ft.as_ref().map(|n| n.iter().map(|&c| c as char).collect());
        a.kind = match ft.as_deref() {
            Some(b"Tx") => Kind::Text,
            Some(b"Btn") => Kind::Button,
            Some(b"Ch") => Kind::Choice,
            Some(b"Sig") => Kind::Sig,
            _ => Kind::OtherWidget,
        };
        let v_raw = self.inheritable(&d, r, "V", true);
        let mut field_value = decode_form_value(v_raw.as_ref());
        let dv = self.inheritable(&d, r, "DV", true);
        let default_value = decode_form_value(dv.as_ref());
        if v_raw.is_none() && !matches!(default_value, FV::Null) {
            field_value = default_value;
        }
        a.alt_text = str_of(self.doc.get(&d, "TU").as_ref());
        // setDefaultAppearance: `new DefaultAppearanceEvaluator(da)` lexes two
        // tokens outside parse()'s try/catch, so a lexer error there rejects
        // the whole annotation.
        let da = match self.inheritable(&d, r, "DA", false) {
            Some(Obj::Str(s)) if !s.is_empty() => Some(s),
            Some(Obj::Str(_)) | None | Some(Obj::Null) => self.acro_da.clone(),
            Some(Obj::Bool(false)) => self.acro_da.clone(),
            Some(Obj::Num(n)) if n == 0.0 || n.is_nan() => self.acro_da.clone(),
            Some(_) => None,
        };
        if da_first_tokens_throw(da.as_deref().unwrap_or(b"")) {
            a.failed = true;
            return a;
        }
        let ff = match self.inheritable(&d, r, "Ff", false) {
            Some(Obj::Num(n)) if n.fract() == 0.0 && n >= 0.0 => ((n as u64) & 0xffff_ffff) as u32,
            _ => 0,
        };
        a.read_only = ff & READONLY != 0;
        match a.kind {
            Kind::Button => {
                let is_radio = ff & RADIO != 0;
                let is_push = ff & PUSHBUTTON != 0;
                a.checkbox = !is_radio && !is_push;
                a.radio = is_radio && !is_push;
                a.pushbutton = is_push;
                if a.radio {
                    if let Some(Obj::Dict(ap)) = self.doc.get(&d, "AP") {
                        if let Some(Obj::Dict(n)) = self.doc.get(&ap, "N") {
                            for k in n.keys_js() {
                                if k != b"Off" {
                                    a.button_value = Some(pdf_string(&k));
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Kind::Choice => {
                let mut options: Vec<Option<String>> = Vec::new();
                if let Some(Obj::Arr(opts)) = self.inheritable(&d, r, "Opt", false) {
                    self.options_left = self.options_left.saturating_sub(opts.len());
                    for o in opts.iter().take(self.options_left) {
                        let o = self.doc.resolve(o);
                        let ev = match &o {
                            Obj::Arr(pair) => {
                                let first = pair.first().cloned().unwrap_or(Obj::Null);
                                let first = self.doc.resolve(&first);
                                decode_form_value(Some(&first))
                            }
                            other => decode_form_value(Some(other)),
                        };
                        options.push(match ev {
                            FV::Str(s) => Some(s),
                            _ => None,
                        });
                    }
                }
                let indices = self.doc.get_array(&d, "I");
                let has_indices = matches!(&indices, Some(Obj::Arr(i)) if !i.is_empty());
                let fv: Vec<Option<String>> = if !has_indices {
                    match field_value {
                        FV::Str(s) => vec![Some(s)],
                        FV::Arr(v) => v.into_iter().map(Some).collect(),
                        FV::Null => vec![],
                    }
                } else {
                    let mut out = Vec::new();
                    if let Some(Obj::Arr(idx)) = indices {
                        for i in idx.iter() {
                            if let Some(n) = i.int() {
                                if n >= 0 && (n as usize) < options.len() {
                                    out.push(options[n as usize].clone());
                                }
                            }
                        }
                    }
                    out
                };
                if options.is_empty() && !fv.is_empty() {
                    options = fv;
                }
                a.options = options;
                a.combo = ff & COMBO != 0;
            }
            _ => {}
        }
        a
    }

    fn field_object(&self, a: &Ann) -> Option<FieldObj> {
        match a.kind {
            Kind::Text => Some(FieldObj {
                ty: "text".into(),
                editable: Some(!a.read_only),
                export_values: None,
                items: vec![],
            }),
            Kind::Button => {
                let ty = if a.checkbox {
                    "checkbox"
                } else if a.radio {
                    "radiobutton"
                } else {
                    "button"
                };
                Some(FieldObj {
                    ty: ty.into(),
                    editable: Some(!a.read_only),
                    export_values: if a.radio {
                        a.button_value.clone()
                    } else {
                        None
                    },
                    items: vec![],
                })
            }
            Kind::Choice => Some(FieldObj {
                ty: if a.combo {
                    "combobox".into()
                } else {
                    "listbox".into()
                },
                editable: Some(!a.read_only),
                export_values: None,
                items: a.options.clone(),
            }),
            Kind::Sig => Some(FieldObj {
                ty: "signature".into(),
                editable: None,
                export_values: None,
                items: vec![],
            }),
            Kind::OtherWidget => None,
            Kind::NotWidget => {
                if a.kid_ids {
                    Some(FieldObj {
                        ty: String::new(),
                        editable: None,
                        export_values: None,
                        items: vec![],
                    })
                } else {
                    None
                }
            }
        }
    }

    fn collect_fields(
        &mut self,
        name: String,
        parent: Option<(u32, u32)>,
        field_ref: &Obj,
        out: &mut Vec<(String, Vec<FieldObj>)>,
        visited: &mut HashSet<u32>,
        depth: u32,
    ) -> bool {
        // Returns false when pdf.js' #collectFieldObjects would throw (a fetch
        // outside AnnotationFactory.create failed), which rejects getFieldObjects.
        let (n, g) = match field_ref {
            Obj::Ref(n, g) => (*n, *g),
            _ => return true,
        };
        if self.annots_left == 0 {
            return false;
        }
        if depth > 200 || name.len() > MAX_NAME || !visited.insert(n) {
            return true;
        }
        let e0 = self.doc.rt_errors;
        let field = match self.doc.fetch(n, g) {
            Obj::Dict(d) => d,
            _ => return self.doc.rt_errors == e0,
        };
        let subtype = self.doc.get(&field, "Subtype");
        if self.doc.rt_errors != e0 {
            return false;
        }
        if matches!(&subtype, Some(Obj::Name(s)) if s == b"Link") {
            return true;
        }
        let mut name = name;
        if field.has("T") {
            let part = str_of(self.doc.get(&field, "T").as_ref());
            name = if name.is_empty() {
                part
            } else {
                format!("{}.{}", name, part)
            };
        } else {
            let mut obj: Obj = Obj::Dict(field.clone());
            for _ in 0..1000 {
                let next = match &obj {
                    Obj::Dict(d) => d
                        .get_raw("Parent")
                        .cloned()
                        .or_else(|| parent.map(|p| Obj::Ref(p.0, p.1))),
                    _ => None,
                };
                let next = match next {
                    Some(x) => x,
                    None => break,
                };
                let resolved = match next {
                    Obj::Ref(rn, rg) => {
                        if visited.contains(&rn) {
                            break;
                        }
                        self.doc.fetch(rn, rg)
                    }
                    other => other,
                };
                match &resolved {
                    Obj::Dict(d) => {
                        if d.has("T") {
                            let part = str_of(self.doc.get(d, "T").as_ref());
                            name = if name.is_empty() {
                                part
                            } else {
                                format!("{}.{}", name, part)
                            };
                            break;
                        }
                    }
                    _ => break,
                }
                obj = resolved;
            }
        }
        if let Some(p) = parent {
            if !field.has("Parent") && matches!(&subtype, Some(Obj::Name(s)) if s == b"Widget") {
                self.orphans.insert((n, g), p);
            }
        }
        if self.doc.rt_errors != e0 {
            return false;
        }
        let ann = self.create(Some((n, g)), field.clone(), true);
        let fo = if ann.failed {
            None
        } else {
            self.field_object(&ann)
        };
        match out.iter_mut().find(|(k, _)| *k == name) {
            Some((_, v)) => {
                if let Some(fo) = fo {
                    v.push(fo);
                }
            }
            None => out.push((name.clone(), fo.into_iter().collect())),
        }
        if !field.has("Kids") {
            return true;
        }
        let e1 = self.doc.rt_errors;
        let kids = self.doc.get(&field, "Kids");
        if self.doc.rt_errors != e1 {
            return false;
        }
        if let Some(Obj::Arr(kids)) = kids {
            for kid in kids.iter() {
                if !self.collect_fields(name.clone(), Some((n, g)), kid, out, visited, depth + 1) {
                    return false;
                }
            }
        }
        true
    }

    fn globals_ok(&mut self, root: &Rc<Dict>, acro: &Rc<Dict>) -> bool {
        let e0 = self.doc.rt_errors;
        // xfaData
        if let Some(Obj::Arr(xfa)) = self.doc.get(acro, "XFA") {
            let mut i = 0;
            while i + 1 < xfa.len() {
                let _ = self.doc.resolve(&xfa[i]);
                if let Obj::Stream(st) = self.doc.resolve(&xfa[i + 1]) {
                    let _ = self.doc.decode_stream(&st, false);
                }
                i += 2;
            }
        } else if let Some(Obj::Stream(st)) = self.doc.get(acro, "XFA") {
            let _ = self.doc.decode_stream(&st, false);
        }
        // baseUrl
        if let Some(Obj::Dict(uri)) = self.doc.get(root, "URI") {
            let _ = self.doc.get(&uri, "Base");
        }
        // attachments: Names -> EmbeddedFiles name tree
        if let Some(Obj::Dict(names)) = self.doc.get(root, "Names") {
            if let Some(ef) = names.get_raw("EmbeddedFiles").cloned() {
                let mut stack = vec![ef];
                let mut seen = HashSet::new();
                while let Some(node) = stack.pop() {
                    if let Obj::Ref(n, _) = &node {
                        if !seen.insert(*n) {
                            continue;
                        }
                    }
                    let d = match self.doc.resolve(&node) {
                        Obj::Dict(d) => d,
                        _ => continue,
                    };
                    if let Some(Obj::Arr(kids)) = self.doc.get(&d, "Kids") {
                        stack.extend(kids.iter().cloned());
                    }
                    if let Some(Obj::Arr(nm)) = self.doc.get(&d, "Names") {
                        let mut i = 1;
                        while i < nm.len() {
                            if let Obj::Dict(fs) = self.doc.resolve(&nm[i]) {
                                if let Some(Obj::Dict(efd)) = self.doc.get(&fs, "EF") {
                                    let f = self
                                        .doc
                                        .get(&efd, "F")
                                        .or_else(|| self.doc.get(&efd, "UF"));
                                    if let Some(Obj::Stream(st)) = f {
                                        let _ = self.doc.decode_stream(&st, false);
                                    }
                                }
                            }
                            i += 2;
                        }
                    }
                }
            }
        }
        self.doc.rt_errors == e0
    }

    fn pages(&mut self) -> Result<Vec<(Option<(u32, u32)>, Rc<Dict>)>, String> {
        let t = self.doc.trailer();
        let root = match self.doc.get(&t, "Root") {
            Some(Obj::Dict(d)) => d,
            _ => return Err("no root".into()),
        };
        let top_raw = root.get_raw("Pages").cloned();
        let top = match top_raw.as_ref().map(|x| self.doc.resolve(x)) {
            Some(Obj::Dict(d)) => d,
            _ => return Err("no pages".into()),
        };
        let count = match self.doc.get(&top, "Count") {
            Some(Obj::Num(n)) if n.fract() == 0.0 => n,
            _ => return Err("Page count in top-level pages dictionary is not an integer.".into()),
        };
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut stack: Vec<Obj> = vec![top_raw.unwrap_or(Obj::Null)];
        while let Some(node) = stack.pop() {
            if out.len() > 100_000 {
                break;
            }
            let (r, d) = match node {
                Obj::Ref(n, g) => {
                    if !visited.insert(n) {
                        return Err("Pages tree contains circular reference.".into());
                    }
                    match self.doc.fetch(n, g) {
                        Obj::Dict(d) => (Some((n, g)), d),
                        _ => {
                            return Err(
                                "Page dictionary kid reference points to wrong type of object."
                                    .into(),
                            )
                        }
                    }
                }
                Obj::Dict(d) => (None, d),
                _ => return Err("Page dictionary kid object is not a dictionary.".into()),
            };
            let ty = self.doc.get(&d, "Type");
            let is_page = matches!(&ty, Some(Obj::Name(t)) if t == b"Page") || !d.has("Kids");
            if is_page {
                out.push((r, d));
                continue;
            }
            match self.doc.get(&d, "Kids") {
                Some(Obj::Arr(kids)) => {
                    for k in kids.iter().rev() {
                        stack.push(k.clone());
                    }
                }
                _ => return Err("Page dictionary kids object is not an array.".into()),
            }
        }
        let n = (count.max(0.0) as usize).min(out.len());
        out.truncate(n);
        Ok(out)
    }

    fn page_box(&mut self, d: &Rc<Dict>, r: Option<(u32, u32)>, key: &str) -> Option<[f64; 4]> {
        match self.inheritable(d, r, key, true) {
            Some(Obj::Arr(a)) if a.len() == 4 && a.iter().all(|x| matches!(x, Obj::Num(_))) => {
                let v: Vec<f64> = a.iter().map(|x| x.num().unwrap_or(0.0)).collect();
                let b = [
                    v[0].min(v[2]),
                    v[1].min(v[3]),
                    v[0].max(v[2]),
                    v[1].max(v[3]),
                ];
                if b[2] - b[0] > 0.0 && b[3] - b[1] > 0.0 {
                    Some(b)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// `page.getViewport({ scale: 1 }).height`
    fn page_height(&mut self, d: &Rc<Dict>, r: Option<(u32, u32)>) -> f64 {
        let media = self
            .page_box(d, r, "MediaBox")
            .unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let crop = self.page_box(d, r, "CropBox").unwrap_or(media);
        let mut view = media;
        if crop != media {
            let xl = crop[0].min(crop[2]).max(media[0].min(media[2]));
            let xh = crop[0].max(crop[2]).min(media[0].max(media[2]));
            let yl = crop[1].min(crop[3]).max(media[1].min(media[3]));
            let yh = crop[1].max(crop[3]).min(media[1].max(media[3]));
            if xl <= xh && yl <= yh && xh - xl > 0.0 && yh - yl > 0.0 {
                view = [xl, yl, xh, yh];
            }
        }
        let rot = match self.inheritable(d, r, "Rotate", false) {
            Some(Obj::Num(n)) => n,
            _ => 0.0,
        };
        let mut rot = if rot % 90.0 != 0.0 || rot.is_nan() {
            0.0
        } else if rot >= 360.0 {
            rot % 360.0
        } else if rot < 0.0 {
            (rot % 360.0 + 360.0) % 360.0
        } else {
            rot
        };
        if rot == 0.0 {
            rot = 0.0;
        }
        let uu = match self.doc.get(d, "UserUnit") {
            Some(Obj::Num(n)) if n > 0.0 => n,
            _ => 1.0,
        };
        if rot == 90.0 || rot == 270.0 {
            (view[2] - view[0]) * uu
        } else {
            (view[3] - view[1]) * uu
        }
    }

    /// `page.getAnnotations()` widgets; Err when it would reject.
    fn page_widgets(&mut self, d: &Rc<Dict>, r: Option<(u32, u32)>) -> Result<Vec<Ann>, ()> {
        let e0 = self.doc.rt_errors;
        let annots = self.inheritable(d, r, "Annots", false);
        if self.doc.rt_errors != e0 {
            return Err(());
        }
        let annots = match annots {
            Some(Obj::Arr(a)) => a,
            _ => return Ok(vec![]),
        };
        let mut widgets = Vec::new();
        for a in annots.iter() {
            if self.annots_left == 0 || self.options_left == 0 {
                return Err(());
            }
            let (ar, ad) = match a {
                Obj::Ref(n, g) => match self.doc.fetch(*n, *g) {
                    Obj::Dict(d) => (Some((*n, *g)), d),
                    _ => continue,
                },
                Obj::Dict(d) => (None, d.clone()),
                _ => continue,
            };
            let ann = self.create(ar, ad, false);
            if ann.is_widget && !ann.failed {
                widgets.push(ann);
            }
        }
        Ok(widgets)
    }
}

fn is_mechanical(name: &str) -> bool {
    name.chars()
        .any(|c| matches!(c, '[' | ']' | '(' | ')' | '.'))
        || (!name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
}

/// Order a list of (name, value) the way JS orders plain-object keys.
fn js_order<T>(v: Vec<(String, T)>) -> Vec<(String, T)> {
    let mut idx = Vec::new();
    let mut rest = Vec::new();
    for (k, x) in v {
        match crate::json::is_array_index(&k) {
            Some(n) => idx.push((n, k, x)),
            None => rest.push((k, x)),
        }
    }
    idx.sort_by_key(|x| x.0);
    let mut out: Vec<(String, T)> = idx.into_iter().map(|(_, k, x)| (k, x)).collect();
    out.extend(rest);
    out
}

pub fn probe(src: Box<dyn ReadAt>) -> Probe {
    let none = || Probe {
        schema: None,
        fields: vec![],
    };
    let mut doc = match Doc::open(src) {
        Ok(d) => d,
        Err(_) => return none(),
    };
    let mut cx = Ctx {
        doc: &mut doc,
        orphans: HashMap::new(),
        acro_da: None,
        annots_left: MAX_ANNOTS,
        options_left: MAX_OPTIONS,
    };
    // numPages must be valid for the document to load at all.
    let pages = match cx.pages() {
        Ok(p) => p,
        Err(_) => return none(),
    };
    if cx.doc.broken {
        return none();
    }
    cx.doc.loaded = true;
    let t = cx.doc.trailer();
    let root = match cx.doc.get(&t, "Root") {
        Some(Obj::Dict(d)) => d,
        _ => return none(),
    };
    let acro = match cx.doc.get(&root, "AcroForm") {
        Some(Obj::Dict(d)) => d,
        _ => return none(),
    };
    cx.acro_da = match cx.doc.get(&acro, "DA") {
        Some(Obj::Str(s)) => Some(s),
        _ => None,
    };
    let fields = match cx.doc.get(&acro, "Fields") {
        Some(Obj::Arr(f)) if !f.is_empty() => f,
        _ => return none(),
    };
    // AnnotationFactory.createGlobals: xfaDatasets, baseUrl and attachments
    // are read without a try/catch; a failure there makes getFieldObjects null.
    if !cx.globals_ok(&root, &acro) {
        return none();
    }
    let mut all: Vec<(String, Vec<FieldObj>)> = Vec::new();
    let mut visited = HashSet::new();
    for f in fields.iter() {
        if !cx.collect_fields(String::new(), None, f, &mut all, &mut visited, 0) {
            return none();
        }
    }
    let all: Vec<(String, Vec<FieldObj>)> =
        js_order(all.into_iter().filter(|(_, v)| !v.is_empty()).collect());
    if all.is_empty() {
        return none();
    }

    // page annotations (shared by extractFormSchema labels and field info)
    // A page whose getAnnotations() rejects ends the label scan (try around the
    // loop in extractFormSchema) and empties fieldInfo (outer catch).
    let mut page_anns: Vec<(f64, Vec<Ann>)> = Vec::new();
    let mut pages_failed = false;
    for (r, d) in &pages {
        let h = cx.page_height(d, *r);
        match cx.page_widgets(d, *r) {
            Ok(w) => page_anns.push((h, w)),
            Err(()) => {
                pages_failed = true;
                break;
            }
        }
    }

    if cx.annots_left == 0 || cx.options_left == 0 {
        return none();
    }

    // extractFormSchema
    let mut props: Vec<(String, Map<String, Value>)> = Vec::new();
    for (name, fos) in &all {
        let field = fos.iter().find(|f| !f.ty.is_empty()).unwrap_or(&fos[0]);
        if field.editable != Some(true) {
            continue;
        }
        let mut m = Map::new();
        match field.ty.as_str() {
            "text" => {
                put(&mut m, "type", "string");
                put(&mut m, "title", name.as_str());
            }
            "checkbox" => {
                put(&mut m, "type", "boolean");
                put(&mut m, "title", name.as_str());
            }
            "radiobutton" => {
                let opts: Vec<Value> = fos
                    .iter()
                    .filter_map(|f| f.export_values.clone())
                    .filter(|v| !v.is_empty() && v != "Off")
                    .map(Value::String)
                    .collect();
                put(&mut m, "type", "string");
                put(&mut m, "title", name.as_str());
                if !opts.is_empty() {
                    put(&mut m, "enum", opts);
                }
            }
            "combobox" | "listbox" => {
                let items: Vec<Value> = field
                    .items
                    .iter()
                    .filter_map(|i| i.clone())
                    .filter(|s| !s.is_empty())
                    .map(Value::String)
                    .collect();
                put(&mut m, "type", "string");
                put(&mut m, "title", name.as_str());
                if !items.is_empty() {
                    put(&mut m, "enum", items);
                }
            }
            _ => continue,
        }
        match props.iter_mut().find(|(k, _)| k == name) {
            Some(e) => e.1 = m,
            None => props.push((name.clone(), m)),
        }
    }
    let mut labels: HashMap<String, String> = HashMap::new();
    for (_, anns) in &page_anns {
        for a in anns {
            if !a.field_name.is_empty() && !a.alt_text.is_empty() {
                labels.insert(a.field_name.clone(), a.alt_text.clone());
            }
        }
    }
    for (name, p) in props.iter_mut() {
        if let Some(l) = labels.get(name) {
            p.insert("title".into(), Value::String(l.clone()));
        }
    }
    let mechanical = props
        .iter()
        .any(|(n, _)| !labels.contains_key(n) && is_mechanical(n));
    let schema = if props.is_empty() || mechanical {
        None
    } else {
        let mut pm = Map::new();
        for (k, v) in js_order(props) {
            pm.insert(k, Value::Object(v));
        }
        let mut s = Map::new();
        put(&mut s, "type", "object");
        s.insert("properties".into(), Value::Object(pm));
        Some(Value::Object(s))
    };

    // extractFormFieldInfo
    let mut infos = Vec::new();
    for (i, (h, anns)) in page_anns.iter().enumerate() {
        for a in anns {
            let x1 = a.rect[0];
            let y1 = a.rect[1];
            let x2 = a.rect[2];
            let y2 = a.rect[3];
            let options = if a.kind == Kind::Choice && !a.options.is_empty() {
                let o: Vec<String> = a.options.iter().filter_map(|x| x.clone()).collect();
                if o.is_empty() {
                    None
                } else {
                    Some(o)
                }
            } else {
                None
            };
            infos.push(FieldInfo {
                name: a.field_name.clone(),
                ty: a
                    .field_type
                    .clone()
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "unknown".into()),
                page: i + 1,
                x: js_round(x1),
                y: js_round(h - y2),
                width: js_round(x2 - x1),
                height: js_round(y2 - y1),
                label: if a.alt_text.is_empty() {
                    None
                } else {
                    Some(a.alt_text.clone())
                },
                export_value: if a.radio {
                    a.button_value.clone()
                } else {
                    None
                },
                options,
            });
        }
    }
    if pages_failed {
        infos.clear();
    }
    Probe {
        schema,
        fields: infos,
    }
}

/// pdf.js content-stream Lexer (with EvaluatorPreprocessor.opMap as
/// knownCommands): does reading the first two tokens of `s` throw?
fn da_first_tokens_throw(s: &[u8]) -> bool {
    const KNOWN: &[&[u8]] = &[
        b"w", b"J", b"j", b"M", b"d", b"ri", b"i", b"gs", b"q", b"Q", b"cm", b"m", b"l", b"c",
        b"v", b"y", b"h", b"re", b"S", b"s", b"f", b"F", b"f*", b"B", b"B*", b"b", b"b*", b"n",
        b"W", b"W*", b"BT", b"ET", b"Tc", b"Tw", b"Tz", b"TL", b"Tf", b"Tr", b"Ts", b"Td", b"TD",
        b"Tm", b"T*", b"Tj", b"TJ", b"'", b"\"", b"d0", b"d1", b"CS", b"cs", b"SC", b"SCN", b"sc",
        b"scn", b"G", b"g", b"RG", b"rg", b"K", b"k", b"sh", b"BI", b"ID", b"EI", b"Do", b"MP",
        b"DP", b"BMC", b"BDC", b"EMC", b"BX", b"EX", b"BM", b"BD", b"true", b"fa", b"fal", b"fals",
        b"false", b"nu", b"nul", b"null",
    ];
    fn special(c: u8) -> u8 {
        match c {
            0 | 9 | 10 | 12 | 13 | 32 => 1,
            b'%' | b'(' | b')' | b'/' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' => 2,
            _ => 0,
        }
    }
    let at = |i: usize| -> i32 { s.get(i).map(|&c| c as i32).unwrap_or(-1) };
    let mut i = 0usize;
    for _ in 0..2 {
        // skip whitespace / comments
        let mut comment = false;
        loop {
            let ch = at(i);
            if ch < 0 {
                return false;
            }
            if comment {
                if ch == 10 || ch == 13 {
                    comment = false;
                }
            } else if ch == b'%' as i32 {
                comment = true;
            } else if special(ch as u8) != 1 {
                break;
            }
            i += 1;
        }
        let ch = at(i) as u8;
        match ch {
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let mut c = at(i);
                if c == b'-' as i32 {
                    i += 1;
                    c = at(i);
                    if c == b'-' as i32 {
                        i += 1;
                        c = at(i);
                    }
                } else if c == b'+' as i32 {
                    i += 1;
                    c = at(i);
                }
                while c == 10 || c == 13 {
                    i += 1;
                    c = at(i);
                }
                if c == b'.' as i32 {
                    i += 1;
                    c = at(i);
                }
                if !(0x30..=0x39).contains(&c) {
                    let ws = c >= 0 && special(c as u8) == 1;
                    if ws || c == 0x28 || c == 0x3c || c == -1 {
                        continue;
                    }
                    return true;
                }
                let mut divide = false;
                loop {
                    i += 1;
                    let c = at(i);
                    if c < 0 {
                        break;
                    }
                    if (0x30..=0x39).contains(&c) || c == b'-' as i32 {
                        continue;
                    }
                    if c == b'.' as i32 {
                        if divide {
                            break;
                        }
                        divide = true;
                        continue;
                    }
                    if c == b'E' as i32 || c == b'e' as i32 {
                        let p = at(i + 1);
                        if p == b'+' as i32 || p == b'-' as i32 {
                            i += 1;
                        } else if !(0x30..=0x39).contains(&p) {
                            break;
                        }
                        continue;
                    }
                    break;
                }
            }
            b'(' => {
                let mut depth = 1;
                i += 1;
                loop {
                    let c = at(i);
                    if c < 0 {
                        break;
                    }
                    i += 1;
                    match c as u8 {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        b'\\' => {
                            if at(i) < 0 {
                                break;
                            }
                            i += 1;
                        }
                        _ => {}
                    }
                }
            }
            b'/' => {
                i += 1;
                while at(i) >= 0 && special(at(i) as u8) == 0 {
                    i += 1;
                }
            }
            b'[' | b']' | b'{' | b'}' => i += 1,
            b'<' => {
                i += 1;
                if at(i) == b'<' as i32 {
                    i += 1;
                } else {
                    while at(i) >= 0 && at(i) != b'>' as i32 {
                        i += 1;
                    }
                    if at(i) >= 0 {
                        i += 1;
                    }
                }
            }
            b'>' => {
                i += 1;
                if at(i) == b'>' as i32 {
                    i += 1;
                }
            }
            b')' => return true,
            _ => {
                let first = ch;
                if !(0x20..=0x7f).contains(&first) {
                    let n = at(i + 1);
                    if (0x20..=0x7f).contains(&n) {
                        i += 1;
                        continue;
                    }
                }
                let mut tok: Vec<u8> = vec![first];
                let mut known = KNOWN.contains(&tok.as_slice());
                loop {
                    i += 1;
                    let c = at(i);
                    if c < 0 || special(c as u8) != 0 {
                        break;
                    }
                    let mut poss = tok.clone();
                    poss.push(c as u8);
                    if known && !KNOWN.contains(&poss.as_slice()) {
                        break;
                    }
                    if tok.len() == 128 {
                        return true;
                    }
                    tok = poss;
                    known = KNOWN.contains(&tok.as_slice());
                }
            }
        }
    }
    false
}

#[cfg(test)]
#[path = "../tests/common/pdfgen.rs"]
mod pdfgen;

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl ReadAt for Mem {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn read(&mut self, off: u64, len: usize) -> Result<Vec<u8>, String> {
            Ok(self.0[off as usize..off as usize + len].to_vec())
        }
    }

    /// Same stack as a tool call; a debug build also checks every addition.
    fn probe_names(data: Vec<u8>) -> Vec<String> {
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                probe(Box::new(Mem(data)))
                    .fields
                    .into_iter()
                    .map(|f| f.name)
                    .collect()
            })
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn reads_plain_and_compressed_forms() {
        assert_eq!(probe_names(pdfgen::form()), ["name"]);
        assert_eq!(probe_names(pdfgen::compressed_form("", "")), ["name"]);
    }

    #[test]
    fn survives_hostile_files() {
        for (name, data) in pdfgen::hostile() {
            eprintln!("{name}");
            probe_names(data);
        }
    }

    #[test]
    fn survives_mutated_files() {
        let seeds = [pdfgen::form(), pdfgen::compressed_form("", "")];
        let words: [&[u8]; 8] = [
            b"99999999999999999999",
            b"-1",
            b"4294967295",
            b" 1 0 R ",
            b"<<",
            b"[",
            b"/Prev 9",
            b"/Columns 0",
        ];
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for i in 0..4000 {
            let mut d = seeds[i % seeds.len()].clone();
            for _ in 0..1 + next(4) {
                let at = next(d.len());
                match next(4) {
                    0 => d[at] = next(256) as u8,
                    1 => d.truncate(at.max(1)),
                    2 => drop(d.splice(at..at, words[next(words.len())].iter().copied())),
                    _ => {
                        // replace a number
                        if let Some(s) = (at..d.len()).find(|&k| d[k].is_ascii_digit()) {
                            let e = (s..d.len())
                                .find(|&k| !d[k].is_ascii_digit())
                                .unwrap_or(d.len());
                            d.splice(s..e, words[next(3)].iter().copied());
                        }
                    }
                }
            }
            probe_names(d);
        }
    }
}
