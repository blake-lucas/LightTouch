package org.lighttouch.android

import java.net.URL
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Legacy Store downloads, and every redirect they take, come only from the store and the Internet Archive. */
class StoreDownloadHostsTest {
    @Test fun storeAndArchiveHostsAreAccepted() {
        for (ok in listOf("https://legacystore.app/ipa/179589", "https://ia600705.us.archive.org/25/items/x/A.ipa",
            "https://archive.org/download/x/A.ipa", "https://Archive.org:443/download/x"))
            assertTrue(ok, acceptsStoreDownload(URL(ok)))
    }

    @Test fun otherHostsSchemesAndUsersAreRefused() {
        for (bad in listOf("http://legacystore.app/ipa/1", "https://elsewhere.test/ipa/884", "file:///ipa/885",
            "https://notarchive.org/x", "https://archive.org.evil.test/x", "https://user@archive.org/x",
            "https://legacystore.app@evil.test/x"))
            assertFalse(bad, acceptsStoreDownload(URL(bad)))
        assertFalse(acceptsStoreDownload(null))
        // A protocol-relative redirect resolves to its own host, which is checked like any other.
        assertFalse(acceptsStoreDownload(URL(URL("https://legacystore.app/ipa/1"), "//evil.test/x")))
        assertTrue(acceptsStoreDownload(URL(URL("https://legacystore.app/ipa/1"), "/items/a.ipa")))
    }
}
