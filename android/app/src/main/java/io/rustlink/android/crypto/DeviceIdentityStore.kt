package io.rustlink.android.crypto

import android.content.Context
import org.bouncycastle.asn1.edec.EdECObjectIdentifiers
import org.bouncycastle.asn1.x500.X500Name
import org.bouncycastle.asn1.x509.AlgorithmIdentifier
import org.bouncycastle.asn1.x509.SubjectPublicKeyInfo
import org.bouncycastle.cert.X509v3CertificateBuilder
import org.bouncycastle.crypto.generators.Ed25519KeyPairGenerator
import org.bouncycastle.crypto.params.Ed25519KeyGenerationParameters
import org.bouncycastle.crypto.params.Ed25519PrivateKeyParameters
import org.bouncycastle.crypto.params.Ed25519PublicKeyParameters
import org.bouncycastle.crypto.util.SubjectPublicKeyInfoFactory
import org.bouncycastle.operator.bc.BcEdECContentSignerBuilder
import java.io.File
import java.math.BigInteger
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Date
import java.util.UUID

/**
 * Persistent local Ed25519 X.509 identity stored in app-private storage.
 *
 * Uses BouncyCastle's lightweight crypto primitives directly to avoid conflicts
 * with Android's built-in stripped JCA BC provider.
 */
data class DeviceIdentity(
    val deviceId: String,
    val privateKey: Ed25519PrivateKeyParameters,
    val certDer: ByteArray,
    val fingerprintBytes: ByteArray,
) {
    val fingerprintHex: String = fingerprintBytes.toHexString()

    /**
     * Derives the exact symmetric 6-digit SAS verification code (`XXX-XXX`)
     * matching `rustlink-crypto::CertFingerprint::pairing_code`.
     */
    fun pairingCodeWith(peerFingerprintBytes: ByteArray): String {
        val (first, second) = if (compareUnsigned(fingerprintBytes, peerFingerprintBytes) <= 0) {
            fingerprintBytes to peerFingerprintBytes
        } else {
            peerFingerprintBytes to fingerprintBytes
        }

        val sha = MessageDigest.getInstance("SHA-256")
        sha.update("rustlink-sas-v1".toByteArray(Charsets.UTF_8))
        sha.update(first)
        sha.update(second)
        val digest = sha.digest()

        val unsigned = ((digest[0].toLong() and 0xFF) shl 24) or
            ((digest[1].toLong() and 0xFF) shl 16) or
            ((digest[2].toLong() and 0xFF) shl 8) or
            (digest[3].toLong() and 0xFF)
        val code = (unsigned % 1_000_000L).toInt()
        return String.format("%03d-%03d", code / 1000, code % 1000)
    }

    companion object {
        fun sha256(bytes: ByteArray): ByteArray =
            MessageDigest.getInstance("SHA-256").digest(bytes)

        fun ByteArray.toHexString(): String =
            joinToString("") { "%02x".format(it) }

        fun hexToBytes(hex: String): ByteArray? {
            val clean = hex.trim().lowercase()
            if (clean.length != 64) return null
            return ByteArray(32) { i ->
                val hi = Character.digit(clean[i * 2], 16)
                val lo = Character.digit(clean[i * 2 + 1], 16)
                if (hi < 0 || lo < 0) return null
                ((hi shl 4) or lo).toByte()
            }
        }

        private fun compareUnsigned(a: ByteArray, b: ByteArray): Int {
            val len = minOf(a.size, b.size)
            for (i in 0 until len) {
                val cmp = (a[i].toInt() and 0xFF).compareTo(b[i].toInt() and 0xFF)
                if (cmp != 0) return cmp
            }
            return a.size.compareTo(b.size)
        }
    }
}

object DeviceIdentityStore {
    private const val DIR_NAME = "rustlink_identity"
    private const val FILE_ID = "device_id"
    private const val FILE_KEY = "ed25519.key"
    private const val FILE_CERT = "identity.der"

    @Synchronized
    fun loadOrCreate(context: Context): DeviceIdentity {
        val dir = File(context.filesDir, DIR_NAME).apply { mkdirs() }
        val idFile = File(dir, FILE_ID)
        val keyFile = File(dir, FILE_KEY)
        val certFile = File(dir, FILE_CERT)

        if (idFile.exists() && keyFile.exists() && certFile.exists()) {
            val deviceId = idFile.readText().trim()
            val privKey = Ed25519PrivateKeyParameters(keyFile.readBytes(), 0)
            val certDer = certFile.readBytes()
            return DeviceIdentity(
                deviceId = deviceId,
                privateKey = privKey,
                certDer = certDer,
                fingerprintBytes = DeviceIdentity.sha256(certDer),
            )
        }

        val deviceId = UUID.randomUUID().toString()
        val random = SecureRandom()
        val gen = Ed25519KeyPairGenerator()
        gen.init(Ed25519KeyGenerationParameters(random))
        val kp = gen.generateKeyPair()
        val privKey = kp.private as Ed25519PrivateKeyParameters
        val pubKey = kp.public as Ed25519PublicKeyParameters

        val certDer = buildSelfSignedCert(deviceId, privKey, pubKey, random)

        idFile.writeText(deviceId)
        keyFile.writeBytes(privKey.encoded)
        certFile.writeBytes(certDer)

        return DeviceIdentity(
            deviceId = deviceId,
            privateKey = privKey,
            certDer = certDer,
            fingerprintBytes = DeviceIdentity.sha256(certDer),
        )
    }

    private fun buildSelfSignedCert(
        deviceId: String,
        privKey: Ed25519PrivateKeyParameters,
        pubKey: Ed25519PublicKeyParameters,
        random: SecureRandom,
    ): ByteArray {
        val now = System.currentTimeMillis()
        val notBefore = Date(now - 24L * 60 * 60 * 1000)
        val notAfter = Date(now + 3650L * 24 * 60 * 60 * 1000) // 10 years
        val subject = X500Name("CN=$deviceId, O=RustLink")
        val spki: SubjectPublicKeyInfo = SubjectPublicKeyInfoFactory.createSubjectPublicKeyInfo(pubKey)
        val serial = BigInteger(128, random).abs()

        val builder = X509v3CertificateBuilder(
            subject,
            serial,
            notBefore,
            notAfter,
            subject,
            spki,
        )
        val sigAlgId = AlgorithmIdentifier(EdECObjectIdentifiers.id_Ed25519)
        val signer = BcEdECContentSignerBuilder(sigAlgId).build(privKey)
        return builder.build(signer).encoded
    }
}
