package com.remotedesktop.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for [RelayAddress] and [PhoneText] (no Android framework dependencies). */
class PhoneModelsTest {

    // ---- RelayAddress.normalize ------------------------------------------------------------

    @Test
    fun normalize_addsHttpSchemeAndTrims() {
        assertEquals("http://192.168.1.10:27183", RelayAddress.normalize("  192.168.1.10:27183/  "))
        assertEquals("http://relay.example.com", RelayAddress.normalize("relay.example.com"))
    }

    @Test
    fun normalize_keepsHttpAndHttps() {
        assertEquals("https://relay.example.com", RelayAddress.normalize("https://relay.example.com/"))
        assertEquals("http://127.0.0.1:27183", RelayAddress.normalize("http://127.0.0.1:27183"))
    }

    @Test
    fun normalize_mapsWsSchemesToHttp() {
        assertEquals("http://relay.example.com:27183", RelayAddress.normalize("ws://relay.example.com:27183"))
        assertEquals("https://relay.example.com", RelayAddress.normalize("wss://relay.example.com"))
    }

    @Test
    fun normalize_emptyStaysEmpty() {
        assertEquals("", RelayAddress.normalize(""))
        assertEquals("", RelayAddress.normalize("   "))
    }

    // ---- PhoneText.formatRemaining ---------------------------------------------------------

    @Test
    fun formatRemaining_roundsUpToNextSecond() {
        assertEquals("0:00", PhoneText.formatRemaining(0))
        assertEquals("0:00", PhoneText.formatRemaining(-5))
        assertEquals("0:01", PhoneText.formatRemaining(1))
        assertEquals("0:01", PhoneText.formatRemaining(999))
        assertEquals("0:01", PhoneText.formatRemaining(1000))
        assertEquals("1:01", PhoneText.formatRemaining(60_500))
        assertEquals("5:00", PhoneText.formatRemaining(300_000))
        assertEquals("10:00", PhoneText.formatRemaining(599_001))
    }

    // ---- PhoneText.formatCode --------------------------------------------------------------

    @Test
    fun formatCode_groupsSixDigits() {
        assertEquals("123 456", PhoneText.formatCode("123456"))
        assertEquals("123 456", PhoneText.formatCode(" 123456 "))
    }

    @Test
    fun formatCode_leavesOtherLengthsUntouched() {
        assertEquals("12345", PhoneText.formatCode("12345"))
        assertEquals("", PhoneText.formatCode(""))
    }

    // ---- PhoneText.pairingPayload ----------------------------------------------------------

    @Test
    fun pairingPayload_encodesRelayAndAppendsCode() {
        val p = PhoneText.pairingPayload("http://192.168.1.10:27183/", "123456")
        assertEquals("rd://pair?relay=http%3A%2F%2F192.168.1.10%3A27183&code=123456", p)
        assertTrue(p.startsWith("rd://pair?relay="))
    }

    @Test
    fun pairingPayload_normalizesBareHost() {
        assertEquals(
            "rd://pair?relay=http%3A%2F%2Frelay.example.com&code=000123",
            PhoneText.pairingPayload("relay.example.com", " 000123 "),
        )
    }

    // ---- describe* -------------------------------------------------------------------------

    @Test
    fun describePhase_distinguishesSessionState() {
        assertEquals("未启动", PhoneText.describePhase(HostPhase.STOPPED, false))
        assertEquals("正在连接中继…", PhoneText.describePhase(HostPhase.CONNECTING, false))
        assertEquals("连接断开，正在重连…", PhoneText.describePhase(HostPhase.RECONNECTING, false))
        assertEquals("已连接中继 · 等待控制端", PhoneText.describePhase(HostPhase.READY, false))
        assertEquals("已连接 · 控制端正在控制", PhoneText.describePhase(HostPhase.READY, true))
        assertEquals("连接已终止", PhoneText.describePhase(HostPhase.ERROR, false))
    }

    @Test
    fun describeBackend_mapsWireValues() {
        assertTrue(PhoneText.describeBackend("root").startsWith("Root"))
        assertTrue(PhoneText.describeBackend("nonroot").startsWith("非 Root"))
        assertTrue(PhoneText.describeBackend("none").startsWith("未就绪"))
        assertTrue(PhoneText.describeBackend("").startsWith("未就绪"))
        assertEquals("Root", PhoneText.describeBackendShort("root"))
        assertEquals("非 Root", PhoneText.describeBackendShort("nonroot"))
        assertEquals("未就绪", PhoneText.describeBackendShort("none"))
    }

    @Test
    fun describeRequestedMode_mapsAllModes() {
        assertEquals("自动", PhoneText.describeRequestedMode("auto"))
        assertEquals("Root", PhoneText.describeRequestedMode("root"))
        assertEquals("非 Root", PhoneText.describeRequestedMode("nonroot"))
    }

    @Test
    fun describeRootAvailability_coversAllStates() {
        assertEquals("未检测", PhoneText.describeRootAvailability(null, 0))
        assertEquals("不可用", PhoneText.describeRootAvailability(false, 0))
        assertEquals("可用（su 授权正常）", PhoneText.describeRootAvailability(true, 0))
        assertTrue(PhoneText.describeRootAvailability(true, 2).contains("2/3"))
    }

    @Test
    fun describeFallback_mapsFrozenWires() {
        assertEquals("无", PhoneText.describeFallback(null))
        assertEquals("无", PhoneText.describeFallback(""))
        assertTrue(PhoneText.describeFallback("root_not_granted").contains("root_not_granted"))
        assertTrue(PhoneText.describeFallback("root_unsupported").contains("root_unsupported"))
        assertTrue(PhoneText.describeFallback("root_command_failed").contains("root_command_failed"))
        assertTrue(PhoneText.describeFallback("nonroot_permission_missing").contains("nonroot_permission_missing"))
        assertTrue(PhoneText.describeFallback("policy_disabled").contains("policy_disabled"))
        assertEquals("custom_reason", PhoneText.describeFallback("custom_reason"))
    }

    @Test
    fun describeCapture_mapsBackends() {
        assertTrue(PhoneText.describeCapture("media_projection").startsWith("MediaProjection"))
        assertTrue(PhoneText.describeCapture("root_screencap").startsWith("Root screencap"))
        assertEquals("未就绪", PhoneText.describeCapture("none"))
        assertEquals("未就绪", PhoneText.describeCapture(""))
        assertEquals("weird", PhoneText.describeCapture("weird"))
    }

    @Test
    fun describeInput_handlesEmptyAndFull() {
        assertTrue(PhoneText.describeInput(emptyList(), emptyList(), "none", "none").startsWith("不可用"))
        val pointerOnly = PhoneText.describeInput(listOf("accessibility_nodes"), emptyList(), "none", "none")
        assertTrue(pointerOnly.contains("指针 accessibility_nodes"))
        val full = PhoneText.describeInput(
            listOf("accessibility_nodes"),
            listOf("KEYCODE_HOME", "KEYCODE_BACK"),
            "accessibility_nodes",
            "accessibility",
        )
        assertTrue(full.contains("按键 2 个（accessibility_nodes）"))
        assertTrue(full.contains("文本 accessibility"))
    }

    @Test
    fun describeControllerPlatform_mapsKnownPlatforms() {
        assertEquals("iOS", PhoneText.describeControllerPlatform("ios"))
        assertEquals("Web (PWA)", PhoneText.describeControllerPlatform("web"))
        assertEquals("Windows PC", PhoneText.describeControllerPlatform("windows"))
        assertEquals("Android", PhoneText.describeControllerPlatform("android"))
        assertEquals("Android TV", PhoneText.describeControllerPlatform("android_tv"))
        assertEquals("Android TV", PhoneText.describeControllerPlatform("tv"))
        assertEquals("macOS", PhoneText.describeControllerPlatform("macOS"))
    }

    @Test
    fun describeError_mapsKeyCodes() {
        assertTrue(PhoneText.describeError("AUTH_FAILED", null).contains("AUTH_FAILED"))
        assertTrue(PhoneText.describeError("DEVICE_REPLACED", null).contains("DEVICE_REPLACED"))
        assertTrue(PhoneText.describeError("PAIR_CODE_EXPIRED", null).contains("PAIR_CODE_EXPIRED"))
        assertTrue(PhoneText.describeError("PAIR_ATTEMPTS_EXCEEDED", null).contains("PAIR_ATTEMPTS_EXCEEDED"))
        assertTrue(PhoneText.describeError("UNSUPPORTED_VERSION", null).contains("UNSUPPORTED_VERSION"))
        assertTrue(PhoneText.describeError("RATE_LIMITED", null).contains("RATE_LIMITED"))
        assertEquals("请求无效：bad code", PhoneText.describeError("INVALID_REQUEST", "bad code"))
        assertEquals("请求无效（INVALID_REQUEST）", PhoneText.describeError("INVALID_REQUEST", null))
        assertEquals("服务端说明", PhoneText.describeError("SOMETHING_NEW", "服务端说明"))
        assertEquals("未知错误", PhoneText.describeError(null, null))
    }

    @Test
    fun describeAccountError_mapsLoginAndRegisterErrors() {
        assertTrue(PhoneText.describeAccountError("AUTH_FAILED", null).contains("用户名或密码错误"))
        assertTrue(PhoneText.describeAccountError("AUTH_REQUIRED", null).contains("请先登录"))
        assertTrue(PhoneText.describeAccountError("FORBIDDEN", "bad invite").contains("bad invite"))
        assertEquals(
            "请求无效：username is already taken",
            PhoneText.describeAccountError("INVALID_REQUEST", "username is already taken"),
        )
        assertTrue(PhoneText.describeAccountError("RATE_LIMITED", null).contains("RATE_LIMITED"))
    }
}
