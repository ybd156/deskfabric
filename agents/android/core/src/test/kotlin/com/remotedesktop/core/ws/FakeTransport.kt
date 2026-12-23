package com.remotedesktop.core.ws

/** In-memory [Transport] for tests: records outbound traffic and injects inbound events. */
class FakeTransport : Transport {

    var listener: TransportListener? = null
        private set

    var connectedUrl: String? = null

    val sentTexts = ArrayList<String>()
    val sentBinary = ArrayList<ByteArray>()

    var closedWith: Pair<Int, String>? = null
    var cancelled = false

    /** When true, [connect] does not report `onOpen` (simulates a stuck handshake). */
    var silentConnect = false

    /** When false, [sendText] returns false without recording. */
    var acceptText = true

    override fun connect(url: String, listener: TransportListener) {
        connectedUrl = url
        this.listener = listener
        if (!silentConnect) listener.onOpen()
    }

    override fun sendText(text: String): Boolean {
        if (!acceptText) return false
        sentTexts += text
        return true
    }

    override fun sendBinary(bytes: ByteArray): Boolean {
        sentBinary += bytes
        return true
    }

    override fun close(code: Int, reason: String) {
        closedWith = code to reason
    }

    override fun cancel() {
        cancelled = true
    }

    // ---- server-side injection helpers ---------------------------------------------------

    fun receiveText(text: String) {
        listener?.onText(text)
    }

    fun receiveBinary(bytes: ByteArray) {
        listener?.onBinary(bytes)
    }

    fun serverClose(code: Int, reason: String = "") {
        listener?.onClosed(code, reason)
    }

    fun fail(error: Throwable) {
        listener?.onFailure(error)
    }
}
