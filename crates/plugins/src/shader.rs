use crate::Fault;

// A valid shader is about 100 bytes; the cap keeps accidental or hostile padding from reaching
// the WGSL parser even when validate is called outside Package's size limit.
const MAX_SHADER_BYTES: usize = 1024;

/// Check the plugin shader against the exact shade grammar, then parse and validate the same
/// source with naga. Only the four coefficients returned here reach the GPU and CPU renderers;
/// plugin WGSL itself is never compiled into the static pipeline.
pub fn validate(source: &str) -> Result<[f32; 4], Fault> {
    if source.len() > MAX_SHADER_BYTES {
        return Err(Fault::Shader);
    }
    let mut p = Parser {
        bytes: source.as_bytes(),
        pos: 0,
    };
    p.keyword("fn")?;
    p.keyword("shade")?;
    p.punct("(")?;
    p.param("h")?;
    p.punct(",")?;
    p.param("s")?;
    p.punct(",")?;
    p.param("d")?;
    p.punct(",")?;
    p.param("g")?;
    p.punct(")")?;
    p.punct("->")?;
    p.keyword("f32")?;
    p.punct("{")?;
    p.keyword("return")?;
    let base = p.coefficient()?;
    p.punct("+")?;
    p.keyword("h")?;
    p.punct("*")?;
    let h = p.coefficient()?;
    p.punct("+")?;
    p.keyword("d")?;
    p.punct("*")?;
    let d = p.coefficient()?;
    p.punct("+")?;
    p.keyword("s")?;
    p.punct("*")?;
    p.keyword("g")?;
    p.punct("*")?;
    let sg = p.coefficient()?;
    p.punct(";")?;
    p.punct("}")?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(Fault::Shader);
    }

    // Positive grammar above proves the input is only this one function with four decimal
    // literals, so naga never sees arbitrary plugin WGSL.
    let module = naga::front::wgsl::parse_str(source).map_err(|_| Fault::Shader)?;
    let mut validator =
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty());
    validator.validate(&module).map_err(|_| Fault::Shader)?;

    Ok([base, h, d, sg])
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn keyword(&mut self, expected: &str) -> Result<(), Fault> {
        self.skip_ws();
        let rest = self.bytes.get(self.pos..).ok_or(Fault::Shader)?;
        if !rest.starts_with(expected.as_bytes()) {
            return Err(Fault::Shader);
        }
        self.pos += expected.len();
        if self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return Err(Fault::Shader);
        }
        Ok(())
    }

    fn punct(&mut self, expected: &str) -> Result<(), Fault> {
        self.skip_ws();
        let rest = self.bytes.get(self.pos..).ok_or(Fault::Shader)?;
        if !rest.starts_with(expected.as_bytes()) {
            return Err(Fault::Shader);
        }
        self.pos += expected.len();
        Ok(())
    }

    fn param(&mut self, name: &str) -> Result<(), Fault> {
        self.keyword(name)?;
        self.punct(":")?;
        self.keyword("f32")
    }

    fn coefficient(&mut self) -> Result<f32, Fault> {
        self.skip_ws();
        let start = self.pos;
        if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'2')) {
            return Err(Fault::Shader);
        }
        self.pos += 1;
        if self.bytes.get(self.pos) != Some(&b'.') {
            return Err(Fault::Shader);
        }
        self.pos += 1;
        let frac_start = self.pos;
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) && self.pos - frac_start < 3 {
            self.pos += 1;
        }
        let frac_len = self.pos - frac_start;
        if frac_len == 0 || matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            return Err(Fault::Shader);
        }
        let token = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| Fault::Shader)?;
        let value: f32 = token.parse().map_err(|_| Fault::Shader)?;
        if !value.is_finite() || !(0.0..=2.0).contains(&value) {
            return Err(Fault::Shader);
        }
        Ok(value)
    }
}
