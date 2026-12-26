package io.rustlink.android.transport

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothSocket
import io.rustlink.android.crypto.DeviceIdentity
import org.bouncycastle.tls.AlertDescription
import org.bouncycastle.tls.Certificate
import org.bouncycastle.tls.CertificateRequest
import org.bouncycastle.tls.DefaultTlsClient
import org.bouncycastle.tls.ProtocolVersion
import org.bouncycastle.tls.SignatureAndHashAlgorithm
import org.bouncycastle.tls.TlsAuthentication
import org.bouncycastle.tls.TlsClientProtocol
import org.bouncycastle.tls.TlsCredentials
import org.bouncycastle.tls.TlsFatalAlert
import org.bouncycastle.tls.TlsServerCertificate
import org.bouncycastle.tls.crypto.TlsCryptoParameters
import org.bouncycastle.tls.crypto.impl.bc.BcDefaultTlsCredentialedSigner
import org.bouncycastle.tls.crypto.impl.bc.BcTlsCrypto
import java.io.Closeable
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.UUID

/**
 * Active mutual-TLS 1.3 connection running directly over an Android
 * Bluetooth RFCOMM socket to `rustlinkd`.
 */
class BtTlsConnection(
    private val btSocket: BluetoothSocket,
    private val tlsProtocol: TlsClientProtocol,
    val peerFingerprintBytes: ByteArray,
) : Closeable {
    val input = DataInputStream(tlsProtocol.inputStream)
    val output = DataOutputStream(tlsProtocol.outputStream)
    val peerFingerprintHex: String = with(DeviceIdentity.Companion) { peerFingerprintBytes.toHexString() }

    override fun close() {
        runCatching { tlsProtocol.close() }
        runCatching { btSocket.close() }
    }
}

object BtTlsClient {
    /**
     * Connects to the Linux host's Bluetooth RFCOMM service and performs a
     * mutual TLS 1.3 handshake using Ed25519 client and server certificates.
     *
     * If `expectedFingerprintHex` is a 64-char SHA-256 hex digest (from QR or
     * saved PC store), the server's certificate is verified in constant time
     * during the handshake.
     */
    @SuppressLint("MissingPermission")
    @Throws(IOException::class)
    fun connect(
        adapter: BluetoothAdapter,
        btAddress: String,
        serviceUuid: String,
        identity: DeviceIdentity,
        expectedFingerprintHex: String?,
    ): BtTlsConnection {
        val device = adapter.getRemoteDevice(btAddress)
        val uuid = UUID.fromString(serviceUuid)
        val btSocket = device.createRfcommSocketToServiceRecord(uuid)

        runCatching { adapter.cancelDiscovery() }
        btSocket.connect()

        return try {
            val crypto = BcTlsCrypto(SecureRandom())
            val expectedBytes = expectedFingerprintHex
                ?.takeIf { it.length == 64 }
                ?.let { DeviceIdentity.hexToBytes(it) }

            var capturedPeerFp: ByteArray? = null

            val tlsClient = object : DefaultTlsClient(crypto) {
                override fun getSupportedVersions(): Array<ProtocolVersion> =
                    ProtocolVersion.TLSv13.only()

                override fun getAuthentication(): TlsAuthentication = object : TlsAuthentication {
                    override fun notifyServerCertificate(serverCertificate: TlsServerCertificate) {
                        val leaf = serverCertificate.certificate.getCertificateAt(0)
                            ?: throw TlsFatalAlert(AlertDescription.bad_certificate)
                        val fp = DeviceIdentity.sha256(leaf.encoded)
                        if (expectedBytes != null && !MessageDigest.isEqual(fp, expectedBytes)) {
                            throw TlsFatalAlert(AlertDescription.bad_certificate)
                        }
                        capturedPeerFp = fp
                    }

                    override fun getClientCredentials(certificateRequest: CertificateRequest): TlsCredentials {
                        val certChain = Certificate(arrayOf(crypto.createCertificate(identity.certDer)))
                        return BcDefaultTlsCredentialedSigner(
                            TlsCryptoParameters(context),
                            crypto,
                            identity.privateKey,
                            certChain,
                            SignatureAndHashAlgorithm.ed25519,
                        )
                    }
                }
            }

            val protocol = TlsClientProtocol(btSocket.inputStream, btSocket.outputStream)
            protocol.connect(tlsClient)

            val peerFp = capturedPeerFp
                ?: throw IOException("Server did not present a TLS certificate")
            BtTlsConnection(btSocket, protocol, peerFp)
        } catch (err: Exception) {
            runCatching { btSocket.close() }
            if (err is IOException) throw err
            throw IOException("TLS 1.3 handshake over Bluetooth failed: ${err.message}", err)
        }
    }
}
