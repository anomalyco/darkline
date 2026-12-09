package reader.app

// What a PDF's link may open (the desktop's rule, apps/desktop/src/open_url.rs): the web and mail
// only, never file:, content:, intent:, javascript:, tel: or another app's scheme; nothing that
// hides or reorders what it says (control, space or format characters); a mail link with no header
// past subject, body and addressees (none that attaches a file).

private val SCHEMES = arrayOf("http://", "https://", "mailto:")

/** Whether a link in a document is opened. */
internal fun linkAllowed(uri: String): Boolean {
    val lower = uri.lowercase()
    return uri.length <= 8192 &&
        uri.codePoints().noneMatch { Character.isISOControl(it) || Character.isWhitespace(it) || Character.isSpaceChar(it) || Character.getType(it) == Character.FORMAT.toInt() } &&
        SCHEMES.any { lower.startsWith(it) && lower.length > it.length } &&
        // A raw '\' ends the host for every browser (WHATWG treats it as '/'), so a URI carrying one can open a different host than the pill shows; refuse it (writers encode it as %5C).
        (lower.startsWith("mailto:") || !uri.contains('\\')) &&
        (!lower.startsWith("mailto:") || mailHeadersAllowed(uri))
}

private fun mailHeadersAllowed(uri: String): Boolean {
    val query = uri.substringAfter('?', "")
    if (query.isEmpty()) return true
    return query.split('&').all { h ->
        val key = runCatching { java.net.URLDecoder.decode(h.substringBefore('='), "UTF-8") }.getOrDefault(h.substringBefore('=')).lowercase()
        key in setOf("subject", "body", "cc", "bcc", "to", "")
    }
}
