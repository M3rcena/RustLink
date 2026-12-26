package io.rustlink.android.transport

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothSocket
import io.rustlink.android.crypto.DeviceIdentity
import org.bouncycastle.tls.AlertDescription
import org.bouncycastle.tls.Certificate
import org.bouncycastle.tls.CertificateEntry
import org.bouncycastle.tls.CertificateRequest
import org.bouncycastle.tls.DefaultTlsClient
import org.bouncycastle.tls.ProtocolVersion
import org.bouncycastle.tls.SignatureAndHashAlgorithm
import org.bouncycastle.tls.TlsAuthentication
import org.bouncycastle.tls.TlsClientProtocol
import org.bouncycastle.tls.TlsCredentials
import org.bouncycastle.tls.TlsFatalAlert
import org.bouncycastle.tls.TlsServerCertificate
import org.bouncycastle.tls.TlsUtils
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
    // Matches RUSTLINK_RFCOMM_CHANNEL in crates/rustlink-bluetooth/src/rfcomm.rs.
    private const val FALLBACK_RFCOMM_CHANNEL = 22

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
        val uuid = UUID.fromString(serviceUuid)
        val btSocket = openRfcommSocket(adapter, btAddress, uuid)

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
                        // TLS 1.3 requires echoing the server's certificate_request_context
                        // alongside CertificateEntry[] rather than the TLS 1.2 Certificate(TlsCertificate[]) form.
                        val reqContext = certificateRequest.certificateRequestContext ?: TlsUtils.EMPTY_BYTES
                        val certChain = Certificate(
                            reqContext,
                            arrayOf(CertificateEntry(crypto.createCertificate(identity.certDer), null)),
                        )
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

    /**
     * Opens a Bluetooth RFCOMM channel to `rustlinkd`.
     *
     * Prefers an insecure RFCOMM socket matching BlueZ's `RequireAuthentication=false`
     * profile (all data is authenticated and encrypted by mutual TLS 1.3 inside the
     * stream), then falls back to secure SDP and finally direct RFCOMM channel 22 in
     * case Android's cached SDP table for the PC has not refreshed yet.
     */
    @SuppressLint("MissingPermission")
    @Throws(IOException::class)
    private fun openRfcommSocket(
        adapter: BluetoothAdapter,
        btAddress: String,
        uuid: UUID,
    ): BluetoothSocket {
        val device = adapter.getRemoteDevice(btAddress)
        runCatching { adapter.cancelDiscovery() }

        val attempts: List<() -> BluetoothSocket> = listOf(
            { device.createInsecureRfcommSocketToServiceRecord(uuid) },
            { device.createRfcommSocketToServiceRecord(uuid) },
            {
                val method = device.javaClass.getMethod(
                    "createInsecureRfcommSocket",
                    Int::class.javaPrimitiveType,
                )
                method.invoke(device, FALLBACK_RFCOMM_CHANNEL) as BluetoothSocket
            },
        )

        var lastError: IOException? = null
        for (factory in attempts) {
            var socket: BluetoothSocket? = null
            try {
                socket = factory()
                socket.connect()
                return socket
            } catch (err: Exception) {
                runCatching { socket?.close() }
                lastError = (err as? IOException)
                    ?: IOException(err.message ?: "Bluetooth RFCOMM connect failed", err)
            }
        }

        throw lastError ?: IOException(
            "Could not reach RustLink on PC over Bluetooth. Make sure RustLink is running on your PC.",
        )
    }
}
