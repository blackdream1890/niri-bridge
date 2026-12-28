// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketException
import java.security.KeyStore
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.*

const val PORT = 42811

@Suppress("DEPRECATION")
internal fun Context.wifiAddress(): Inet4Address? {
    val manager = getSystemService(ConnectivityManager::class.java) ?: return null
    for (n in manager.allNetworks) {
        val capabilities = manager.getNetworkCapabilities(n) ?: continue
        if (!capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) continue
        for (a in manager.getLinkProperties(n)?.linkAddresses.orEmpty()) {
            val ip = a.address
            if (ip is Inet4Address && ip.isSiteLocalAddress) return ip
        }
    }
    return null
}

internal fun Context.pins() = getSharedPreferences("pinned-computers", Context.MODE_PRIVATE)

private class ServerKey(private val entry: KeyStore.PrivateKeyEntry) : X509KeyManager {
    override fun chooseServerAlias(type: String?, issuers: Array<out java.security.Principal>?, s: Socket?) =
        if (type == "EC") "phone" else null
    override fun getServerAliases(type: String?, issuers: Array<out java.security.Principal>?) =
        if (type == "EC") arrayOf("phone") else null
    override fun getCertificateChain(alias: String?) = arrayOf(entry.certificate as X509Certificate)
    override fun getPrivateKey(alias: String?) = entry.privateKey
    override fun chooseClientAlias(types: Array<out String>?, issuers: Array<out java.security.Principal>?, s: Socket?) = null
    override fun getClientAliases(type: String?, issuers: Array<out java.security.Principal>?) = null
}

// The peer proves possession of its key during TLS. Only the explicit, persistent
// fingerprint check *after* the handshake grants access to the state and input streams.
private object ClientCertificate : X509TrustManager {
    override fun getAcceptedIssuers() = emptyArray<X509Certificate>()
    override fun checkServerTrusted(chain: Array<out X509Certificate>?, type: String?) {
        throw CertificateException("Client certificate expected")
    }
    override fun checkClientTrusted(chain: Array<out X509Certificate>?, type: String?) {
        val cert = chain?.singleOrNull() ?: throw CertificateException("Expected a single identity")
        cert.checkValidity()
        if (cert.publicKey.algorithm != "EC" || cert.extendedKeyUsage?.contains("1.3.6.1.5.5.7.3.2") != true) {
            throw CertificateException("Incorrect key purpose")
        }
        cert.verify(cert.publicKey)
    }
}

internal fun tlsServer(key: KeyStore.PrivateKeyEntry, address: InetAddress): SSLServerSocket {
    require(address is Inet4Address && address.isSiteLocalAddress)
    val ssl = SSLContext.getInstance("TLSv1.3")
    ssl.init(arrayOf(ServerKey(key)), arrayOf(ClientCertificate), null)
    val server = ssl.serverSocketFactory.createServerSocket() as SSLServerSocket
    try {
        server.useClientMode = false
        server.enabledProtocols = arrayOf("TLSv1.3")
        server.needClientAuth = true
        server.reuseAddress = true
        server.bind(InetSocketAddress(address, PORT), 4)
        return server
    } catch (error: Exception) {
        server.close()
        throw error
    }
}

internal fun SSLSocket.authenticate(address: InetAddress): String {
    if (!inetAddress.isSiteLocalAddress || inetAddress !is Inet4Address || localAddress != address) {
        throw SocketException("Wi-Fi only")
    }
    tcpNoDelay = true
    soTimeout = 3000
    useClientMode = false
    enabledProtocols = arrayOf("TLSv1.3")
    needClientAuth = true
    startHandshake()
    val peer = session.peerCertificates.single() as X509Certificate
    ClientCertificate.checkClientTrusted(arrayOf(peer), "EC")
    return fingerprint(peer.encoded)
}
