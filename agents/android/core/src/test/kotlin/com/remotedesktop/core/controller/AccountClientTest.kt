package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonParser
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.pairing.RelayRestClient
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for account validation, request building, response parsing and the token store. */
class AccountClientTest {

    private val userToken = "rdu_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq"

    // ---- validation --------------------------------------------------------------------------

    @Test
    fun username_normalizesTrimAndLowercase() {
        assertEquals("alice_1", AccountValidation.normalizeUsername("  Alice_1 "))
        assertTrue(AccountValidation.isValidUsername("Alice_1"))
        assertTrue(AccountValidation.isValidUsername("a.b-c"))
        assertTrue(AccountValidation.isValidUsername("abc"))
    }

    @Test
    fun username_rejectsInvalidForms() {
        assertFalse(AccountValidation.isValidUsername("ab"))
        assertFalse(AccountValidation.isValidUsername("-abc"))
        assertFalse(AccountValidation.isValidUsername("abc def"))
        assertFalse(AccountValidation.isValidUsername("用户"))
        assertFalse(AccountValidation.isValidUsername("a".repeat(33)))
        assertNotNull(AccountValidation.usernameError("ab"))
        assertNull(AccountValidation.usernameError("Alice_1"))
    }

    @Test
    fun password_requiresEightTo128CharsWithoutControlChars() {
        assertFalse(AccountValidation.isValidPassword("1234567"))
        assertTrue(AccountValidation.isValidPassword("12345678"))
        assertTrue(AccountValidation.isValidPassword("x".repeat(128)))
        assertFalse(AccountValidation.isValidPassword("x".repeat(129)))
        assertFalse(AccountValidation.isValidPassword("abc\u0007defg"))
        assertNotNull(AccountValidation.passwordError("short"))
        assertNull(AccountValidation.passwordError("correct horse"))
    }

    // ---- request building --------------------------------------------------------------------

    @Test
    fun buildRegisterBody_normalizesUsernameAndIncludesOptionalSignupCode() {
        val withCode = JsonParser.parse(AccountClient.buildRegisterBody("  Alice_1 ", "password1", " INVITE ")) as JsonValue.Obj
        assertEquals("alice_1", withCode.string("username"))
        assertEquals("password1", withCode.string("password"))
        assertEquals("INVITE", withCode.string("signup_code"))

        val withoutCode = JsonParser.parse(AccountClient.buildRegisterBody("bob", "password1", "  ")) as JsonValue.Obj
        assertEquals("bob", withoutCode.string("username"))
        assertFalse(withoutCode.has("signup_code"))
    }

    @Test
    fun buildLoginBody_containsUsernameAndPassword() {
        val obj = JsonParser.parse(AccountClient.buildLoginBody(" Bob ", "secret12")) as JsonValue.Obj
        assertEquals("bob", obj.string("username"))
        assertEquals("secret12", obj.string("password"))
    }

    @Test
    fun authorizationHeader_andTokenFormat() {
        assertEquals("Bearer $userToken", AccountClient.authorizationHeader(userToken))
        assertTrue(AccountClient.isAccountToken(userToken))
        assertFalse(AccountClient.isAccountToken("rdt_" + "A".repeat(43)))
        assertFalse(AccountClient.isAccountToken(null))
    }

    // ---- response parsing --------------------------------------------------------------------

    @Test
    fun parseSessionResponse_readsRegisterAndLoginShape() {
        val text = """{"user_id":"usr_1","username":"Alice_1","user_token":"$userToken","expires_at":1700000000000,"proto":1}"""
        val session = AccountClient.parseSessionResponse(text)
        assertEquals("usr_1", session.userId)
        assertEquals("alice_1", session.username)
        assertEquals(userToken, session.userToken)
        assertEquals(1700000000000L, session.expiresAt)
        assertEquals(1, session.proto)
    }

    @Test
    fun parseSessionResponse_rejectsMalformedTokenAndProto() {
        val badToken = """{"user_id":"usr_1","username":"alice","user_token":"rdt_${"A".repeat(43)}","proto":1}"""
        val e1 = assertThrows(ProtocolException::class.java) { AccountClient.parseSessionResponse(badToken) }
        assertEquals(ErrorCode.INTERNAL, e1.code)

        val badProto = """{"user_id":"usr_1","username":"alice","user_token":"$userToken","proto":99}"""
        val e2 = assertThrows(ProtocolException::class.java) { AccountClient.parseSessionResponse(badProto) }
        assertEquals(ErrorCode.UNSUPPORTED_VERSION, e2.code)
    }

    @Test
    fun parseMeResponse_readsProfile() {
        val profile = AccountClient.parseMeResponse("""{"user_id":"usr_1","username":"Alice","proto":1}""")
        assertEquals("usr_1", profile.userId)
        assertEquals("alice", profile.username)
        assertEquals(1, profile.proto)
    }

    @Test
    fun errorBody_mapsToProtocolExceptionCodes() {
        val badLogin = RelayRestClient.toProtocolException(401, """{"error":{"code":"AUTH_FAILED","message":"invalid username or password"}}""")
        assertEquals(ErrorCode.AUTH_FAILED, badLogin.code)
        assertEquals("invalid username or password", badLogin.message)

        val taken = RelayRestClient.toProtocolException(409, """{"error":{"code":"INVALID_REQUEST","message":"username is already taken"}}""")
        assertEquals(ErrorCode.INVALID_REQUEST, taken.code)

        val forbidden = RelayRestClient.toProtocolException(403, """{"error":{"code":"FORBIDDEN","message":"invalid signup code"}}""")
        assertEquals(ErrorCode.FORBIDDEN, forbidden.code)

        val required = RelayRestClient.toProtocolException(401, """{"error":{"code":"AUTH_REQUIRED","message":"account required"}}""")
        assertEquals(ErrorCode.AUTH_REQUIRED, required.code)
    }

    // ---- account credential store ------------------------------------------------------------

    @Test
    fun inMemoryAccountStore_saveLoadClear() {
        val store = InMemoryAccountCredentialStore()
        assertNull(store.load())

        store.save(AccountCredentials("alice_1", userToken))
        assertEquals(AccountCredentials("alice_1", userToken), store.load())

        store.clear()
        assertNull(store.load())
    }

    @Test
    fun accountCredentials_rejectsMalformedValues() {
        assertTrue(AccountCredentials.isValid("alice_1", userToken))
        assertFalse(AccountCredentials.isValid("Alice_1", userToken))
        assertFalse(AccountCredentials.isValid("alice_1", "rdt_" + "A".repeat(43)))
        assertThrows(IllegalArgumentException::class.java) {
            InMemoryAccountCredentialStore().save(AccountCredentials("alice_1", "not-a-token"))
        }
    }
}
