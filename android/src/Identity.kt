// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.MessageDigest
import java.security.KeyPairGenerator
import javax.security.auth.x500.X500Principal
import java.security.KeyStore
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import org.json.JSONObject

private const val USB_ALIAS = "phone-state-v1"
private const val TLS_ALIAS = "phone-tls-v1"

/** A fresh challenge authenticates each connection. The private key never leaves Android Keystore. */
internal class Identity(lan: Boolean) {
    private val alias = if (lan) TLS_ALIAS else USB_ALIAS
    private val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    val key = synchronized(Identity::class.java) {
        if (!store.containsAlias(alias)) {
            val spec = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .apply {
                    // TLS uses an already-computed digest. Keep the original USB key independent.
                    if (lan) setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_NONE)
                    else setDigests(KeyProperties.DIGEST_SHA256)
                }
                .setCertificateSubject(X500Principal("CN=NiriBridge"))
                .build()
            KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").run {
                initialize(spec)
                generateKeyPair()
            }
        }
        store.getEntry(alias, null) as KeyStore.PrivateKeyEntry
    }

    val fingerprint = fingerprint(key.certificate.encoded)
    private val pub = Base64.encodeToString(key.certificate.publicKey.encoded, Base64.NO_WRAP)

    fun sign(msg: JSONObject, nonce: String, seq: Long) {
        val payload = listOf(nonce, seq, msg.getBoolean("ready"), msg.getBoolean("active"),
            msg.getInt("width"), msg.getInt("height"), msg.getInt("rotation"),
            if (msg.isNull("exit")) "" else msg.getString("exit"), msg.getBoolean("test")).joinToString("|") +
            (if (msg.has("fixture")) "|" + msg.getBoolean("fixture") else "") +
            (if (msg.has("along")) "|" + msg.getInt("along") else "")
        val signature = Signature.getInstance("SHA256withECDSA").run {
            initSign(key.privateKey)
            update(payload.toByteArray(Charsets.UTF_8))
            sign()
        }
        msg.put("seq", seq).put("pub", pub).put("sig", Base64.encodeToString(signature, Base64.NO_WRAP))
    }
}

internal fun fingerprint(certificate: ByteArray) =
    MessageDigest.getInstance("SHA-256").digest(certificate).joinToString("") { "%02X".format(it) }
