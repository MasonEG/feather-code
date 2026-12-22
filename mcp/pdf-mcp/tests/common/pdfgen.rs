//! Tiny generated PDFs for tests (used by the integration and the unit tests).
#![allow(dead_code)]

/// `body` of each object, numbered from 1.
pub fn pdf(objs: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let x = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in offs {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R {trailer_extra} >>\nstartxref\n{x}\n%%EOF\n",
            objs.len() + 1
        )
        .bytes(),
    );
    out
}

/// One page with one text field called `name`.
pub fn form_objects() -> Vec<Vec<u8>> {
    [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /TU (Full name) /Rect [10 10 100 30] >>",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect()
}

pub fn form() -> Vec<u8> {
    pdf(&form_objects(), "")
}

pub fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend(data);
    out.extend(b"\nendstream");
    out
}

pub fn zlib(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
}

/// The form again, with objects 1-4 in an object stream and an xref stream.
/// `extra` goes into the xref stream's dictionary, `first_extra` into the object stream's.
pub fn compressed_form(first_extra: &str, extra: &str) -> Vec<u8> {
    let objs = form_objects();
    let mut header = String::new();
    let mut body = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        header.push_str(&format!("{} {} ", i + 1, body.len()));
        body.extend(o);
        body.push(b'\n');
    }
    let first = header.len();
    let mut data = header.into_bytes();
    data.extend(body);
    let mut out = b"%PDF-1.7\n".to_vec();
    let stm_at = out.len();
    out.extend(b"5 0 obj\n");
    out.extend(stream(
        &format!("/Type /ObjStm /N 4 /First {first} /Filter /FlateDecode {first_extra}"),
        &zlib(&data),
    ));
    out.extend(b"\nendobj\n");
    let x = out.len();
    let mut rows = Vec::new();
    let mut row = |t: u8, a: u32, b: u8| {
        rows.push(t);
        rows.extend(a.to_be_bytes());
        rows.push(b);
    };
    row(0, 0, 0);
    for i in 0..4 {
        row(2, 5, i);
    }
    row(1, stm_at as u32, 0);
    row(1, x as u32, 0);
    out.extend(b"6 0 obj\n");
    out.extend(stream(
        &format!("/Type /XRef /Size 7 /Root 1 0 R /W [1 4 1] /Filter /FlateDecode {extra}"),
        &zlib(&rows),
    ));
    out.extend(format!("\nendobj\nstartxref\n{x}\n%%EOF\n").bytes());
    out
}

/// Files built to crash a PDF reader, by name.
pub fn hostile() -> Vec<(&'static str, Vec<u8>)> {
    let with = |n: usize, body: Vec<u8>| {
        let mut o = form_objects();
        while o.len() < n {
            o.push(b"null".to_vec());
        }
        o[n - 1] = body;
        o
    };
    let huge = "/DecodeParms << /Predictor 12 /Columns 99999999999999999 >>";
    let overflow = "/DecodeParms << /Predictor 2 /Colors 9999999999 /Columns 9999999999 >>";
    let mut chain = form_objects();
    // each stream's length is another stream
    for i in 5..3000 {
        chain.push(format!("<< /Length {} 0 R >>\nstream\nx\nendstream", i + 1).into_bytes());
    }
    chain[0] = b"<< /Type /Catalog /Pages 2 0 R /AcroForm 5 0 R >>".to_vec();

    let mut loop_prev = form();
    let x = loop_prev.windows(5).position(|w| w == b"\nxref").unwrap() + 1;
    let at = loop_prev
        .windows(8)
        .rposition(|w| w == b"/Root 1 ")
        .unwrap();
    loop_prev.splice(at..at, format!("/Prev {x} ").bytes());

    let mut self_length = form();
    self_length.extend(b"9 0 obj\n<< /Length 9 0 R >>\nstream\n");
    // no usable xref: forces the recovery scan
    let mut broken = pdf(
        &with(5, b"<< /Length 5 0 R >>\nstream\nx\nendstream".to_vec()),
        "",
    );
    let at = broken.windows(9).rposition(|w| w == b"startxref").unwrap();
    broken.truncate(at);
    broken.extend(b"startxref\n999999999\n%%EOF\n");

    let bomb = stream("/Filter /FlateDecode", &zlib(&vec![0u8; 100 << 20]));
    let mut bombed = with(5, bomb);
    bombed[0] =
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /XFA 5 0 R >> >>".to_vec();

    // many object stream entries that all parse the same large array
    let n = 3000;
    let header: String = (0..n).map(|i| format!("{} 0 ", i + 10)).collect();
    let mut data = header.clone().into_bytes();
    data.push(b'[');
    data.extend(b"0 ".repeat(20_000));
    data.push(b']');
    let mut overlap = compressed_form("", "");
    let marker = overlap.windows(8).position(|w| w == b"/N 4 /Fi").unwrap();
    let end = overlap.windows(6).position(|w| w == b"endobj").unwrap();
    let start = overlap.windows(7).position(|w| w == b"5 0 obj").unwrap();
    assert!(start < marker && marker < end);
    let mut obj = b"5 0 obj\n".to_vec();
    obj.extend(stream(
        &format!(
            "/Type /ObjStm /N {n} /First {} /Filter /FlateDecode",
            header.len()
        ),
        &zlib(&data),
    ));
    obj.push(b'\n');
    overlap.splice(start..end, obj);

    vec![
        ("huge-columns", compressed_form("", huge)),
        ("huge-columns-objstm", compressed_form(huge, "")),
        ("overflow-tiff", compressed_form("", overflow)),
        ("length-chain", pdf(&chain, "")),
        ("self-length", self_length),
        ("self-length-recovery", broken),
        ("prev-loop", loop_prev),
        (
            "page-cycle",
            pdf(
                &with(2, b"<< /Type /Pages /Kids [2 0 R] /Count 1 >>".to_vec()),
                "",
            ),
        ),
        (
            "field-cycle",
            pdf(
                &with(
                    4,
                    b"<< /Subtype /Widget /FT /Tx /Parent 4 0 R /Kids [4 0 R] /Rect [0 0 1 1] >>"
                        .to_vec(),
                ),
                "",
            ),
        ),
        ("inflate-bomb", pdf(&bombed, "")),
        ("overlapping-objstm", overlap),
    ]
}
