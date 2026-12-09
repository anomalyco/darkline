package reader.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LinksTest {
    /**
     * T05-F01: a raw '\' ends the host for every browser (WHATWG treats it as '/'), so
     * `https://attacker.example\@bank.example/` opens `attacker.example` while a naive authority
     * reader shows `bank.example`. It never passes; the writer's %5C form still does.
     */
    @Test
    fun backslashNeverReachesTheAuthority() {
        assertFalse(linkAllowed("https://attacker.example\\@bank.example/"))
        assertFalse(linkAllowed("http://a.example\\b"))
        assertTrue(linkAllowed("https://example.com/%5C"))
        assertTrue(linkAllowed("mailto:user@example.com"))
    }
}
