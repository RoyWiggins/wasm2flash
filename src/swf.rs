//! SWF container writer.

fn tag(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    if body.len() < 63 {
        out.extend_from_slice(&((code << 6) | body.len() as u16).to_le_bytes());
    } else {
        out.extend_from_slice(&((code << 6) | 0x3f).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(body);
}

fn rect(w: u32, h: u32) -> Vec<u8> {
    // nbits=16 for each of xmin, xmax, ymin, ymax (in twips)
    let vals = [0u32, w * 20, 0, h * 20];
    let nbits = 16u32;
    let mut bits: Vec<bool> = vec![];
    for i in (0..5).rev() {
        bits.push((nbits >> i) & 1 == 1);
    }
    for v in vals {
        for i in (0..nbits).rev() {
            bits.push((v >> i) & 1 == 1);
        }
    }
    let mut out = vec![];
    for chunk in bits.chunks(8) {
        let mut b = 0u8;
        for (i, &bit) in chunk.iter().enumerate() {
            if bit {
                b |= 0x80 >> i;
            }
        }
        out.push(b);
    }
    out
}

pub struct Swf {
    pub width: u32,
    pub height: u32,
    pub fps: u8,
    pub abc: Vec<u8>,
    /// (character id, data) pairs for DefineBinaryData.
    pub binaries: Vec<(u16, Vec<u8>)>,
    /// (character id, class name) pairs; id 0 is the document class.
    pub symbols: Vec<(u16, String)>,
}

impl Swf {
    pub fn write(&self, compress: bool) -> Vec<u8> {
        let mut body = rect(self.width, self.height);
        body.push(0);
        body.push(self.fps);
        body.extend_from_slice(&1u16.to_le_bytes());
        // FileAttributes: AS3 + UseNetwork
        tag(&mut body, 69, &[0x09, 0, 0, 0]);
        // ScriptLimits: max recursion depth, script timeout seconds
        let mut sl = vec![];
        sl.extend_from_slice(&65535u16.to_le_bytes());
        sl.extend_from_slice(&65535u16.to_le_bytes());
        tag(&mut body, 65, &sl);
        tag(&mut body, 9, &[0xEE, 0xEE, 0xEE]);
        for (id, data) in &self.binaries {
            let mut b = vec![];
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(data);
            tag(&mut body, 87, &b);
        }
        let mut doabc = vec![];
        doabc.extend_from_slice(&1u32.to_le_bytes());
        doabc.extend_from_slice(b"tinybrowser\0");
        doabc.extend_from_slice(&self.abc);
        tag(&mut body, 82, &doabc);
        let mut sc = vec![];
        sc.extend_from_slice(&(self.symbols.len() as u16).to_le_bytes());
        for (id, name) in &self.symbols {
            sc.extend_from_slice(&id.to_le_bytes());
            sc.extend_from_slice(name.as_bytes());
            sc.push(0);
        }
        tag(&mut body, 76, &sc);
        tag(&mut body, 1, &[]);
        tag(&mut body, 0, &[]);

        let total = 8 + body.len() as u32;
        let mut out = vec![];
        out.extend_from_slice(if compress { b"CWS" } else { b"FWS" });
        out.push(17);
        out.extend_from_slice(&total.to_le_bytes());
        if compress {
            use std::io::Write;
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
            enc.write_all(&body).unwrap();
            out.extend_from_slice(&enc.finish().unwrap());
        } else {
            out.extend_from_slice(&body);
        }
        out
    }
}
