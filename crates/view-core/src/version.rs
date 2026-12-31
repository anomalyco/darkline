/// Release filenames and stored versions use canonical X.Y.Z, without a tag prefix.
pub fn number(version: &str) -> Option<(u32, u32, u32)> {
    fn part(s: &str) -> Option<u32> {
        if s.starts_with('+') || (s.starts_with('0') && s.len() > 1) {
            return None;
        }
        s.parse().ok()
    }
    let (major, rest) = version.split_once('.')?;
    let (minor, patch) = rest.split_once('.')?;
    Some((part(major)?, part(minor)?, part(patch)?))
}
