package com.remotedesktop.core.ws

import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import java.util.concurrent.TimeUnit

/**
 * OkHttp-backed [Transport] used by the Android host agent.
 *
 * OkHttp answers WebSocket control PINGs automatically and (with `pingInterval`) sends its own
 * periodic PINGs, failing the socket when a PONG is not received — the app-layer `ping`/`pong`
 * in [ProtocolClient] is layered on top for hop RTT measurement (PROTOCOL §8).
 */
class OkHttpTransport(private val client: OkHttpClient = defaultClient()) : Transport {
    private var socket: WebSocket? = null

    override fun connect(url: String, listener: TransportListener) {
        val request = Request.Builder().url(url).build()
        socket = client.newWebSocket(
            request,
            object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    listener.onOpen()
                }

                override fun onMessage(webSocket: WebSocket, text: String) {
                    listener.onText(text)
                }

                override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                    listener.onBinary(bytes.toByteArray())
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    // Echo the close handshake; onClosed fires right after.
                    webSocket.close(code, null)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                    listener.onClosed(code, reason)
                }

                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                    listener.onFailure(t)
                }
            },
        )
    }

    override fun sendText(text: String): Boolean = socket?.send(text) ?: false

    override fun sendBinary(bytes: ByteArray): Boolean = socket?.send(bytes.toByteString()) ?: false

    override fun close(code: Int, reason: String) {
        socket?.close(code, reason)
    }

    override fun cancel() {
        socket?.cancel()
    }

    companion object {
        /**
         * Dedicated WS client: no read timeout (the socket is long-lived; liveness comes from
         * ping/pong), OkHttp pings every 20 s so a dead TCP path is detected at transport level.
         */
        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(0, TimeUnit.MILLISECONDS)
            .writeTimeout(15, TimeUnit.SECONDS)
            .pingInterval(20, TimeUnit.SECONDS)
            .build()
    }
}
