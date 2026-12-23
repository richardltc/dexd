package io.dexd.dex_mobile

import android.content.pm.PackageManager
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class MainActivity : FlutterActivity() {
    companion object {
        private const val KEY_ALIAS = "dexd_wallet_bio_v1"
        private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val BIO_FILE = "biometric_key.json"
        private const val GCM_TAG_BITS = 128
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "io.dexd/app")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "getFilesDir" -> result.success(filesDir.absolutePath)
                    // never copied into Android's backups
                    "getNoBackupDir" -> result.success(noBackupFilesDir.absolutePath)
                    "canUseBiometrics" -> result.success(canUseBiometrics())
                    "hasBiometricKey" -> result.success(hasBiometricKey())
                    "biometricClear" -> {
                        clearBiometricData()
                        result.success(true)
                    }
                    "biometricSavePassword" -> {
                        val password = call.argument<String>("password")
                        if (password.isNullOrEmpty()) {
                            result.error("INVALID_ARG", "Password is required.", null)
                        } else {
                            savePasswordWithBiometrics(password, result)
                        }
                    }
                    "biometricLoadPassword" -> loadPasswordWithBiometrics(result)
                    "swapServiceStart" -> {
                        askToNotify()
                        SwapService.start(this, call.argument<String>("network").orEmpty(), call.argument<String>("test_net").orEmpty())
                        result.success(true)
                    }
                    else -> result.notImplemented()
                }
            }
    }

    /** Asked once, when the first swap starts. The service runs either way; without this its notification is not shown. */
    private fun askToNotify() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || askedToNotify) return
        askedToNotify = true
        if (checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1)
        }
    }

    private var askedToNotify = false

    private fun bioFile(): File = File(filesDir, BIO_FILE)

    private fun loadKeyStore(): KeyStore =
        KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }

    private fun canUseBiometrics(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return false
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bm = getSystemService(BiometricManager::class.java) ?: return false
            bm.canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) ==
                BiometricManager.BIOMETRIC_SUCCESS
        } else {
            packageManager.hasSystemFeature(PackageManager.FEATURE_FINGERPRINT) ||
                packageManager.hasSystemFeature(PackageManager.FEATURE_FACE) ||
                packageManager.hasSystemFeature(PackageManager.FEATURE_IRIS)
        }
    }

    private fun hasBiometricKey(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return false
        return try {
            bioFile().exists() && loadKeyStore().containsAlias(KEY_ALIAS)
        } catch (_: Exception) {
            false
        }
    }

    private fun clearBiometricData() {
        try {
            bioFile().delete()
        } catch (_: Exception) {
        }
        try {
            val ks = loadKeyStore()
            if (ks.containsAlias(KEY_ALIAS)) {
                ks.deleteEntry(KEY_ALIAS)
            }
        } catch (_: Exception) {
        }
    }

    private fun generateBiometricKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
        val builder = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(true)
            .setInvalidatedByBiometricEnrollment(true)
        generator.init(builder.build())
        return generator.generateKey()
    }

    private fun savePasswordWithBiometrics(password: String, result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P || !canUseBiometrics()) {
            result.error("UNAVAILABLE", "Biometrics are not available on this device.", null)
            return
        }
        try {
            clearBiometricData()
            val key = generateBiometricKey()
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.ENCRYPT_MODE, key)

            val prompt = BiometricPrompt.Builder(this)
                .setTitle("Enable biometric unlock")
                .setSubtitle("Protect your wallet password with biometrics")
                .setNegativeButton("Cancel", mainExecutor) { _, _ ->
                    clearBiometricData()
                    result.success(false)
                }
                .build()

            var replied = false
            prompt.authenticate(
                BiometricPrompt.CryptoObject(cipher),
                CancellationSignal(),
                mainExecutor,
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(authResult: BiometricPrompt.AuthenticationResult) {
                        if (replied) return
                        replied = true
                        try {
                            val activeCipher = authResult.cryptoObject?.cipher
                                ?: throw IllegalStateException("Missing crypto cipher")
                            val ciphertext = activeCipher.doFinal(password.toByteArray(Charsets.UTF_8))
                            val payload = JSONObject()
                                .put("iv", Base64.encodeToString(activeCipher.iv, Base64.NO_WRAP))
                                .put("ct", Base64.encodeToString(ciphertext, Base64.NO_WRAP))
                            bioFile().writeText(payload.toString())
                            result.success(true)
                        } catch (e: Exception) {
                            clearBiometricData()
                            result.error("ENCRYPT_FAILED", e.message ?: "Failed to save biometric key.", null)
                        }
                    }

                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                        if (replied) return
                        replied = true
                        clearBiometricData()
                        result.success(false)
                    }
                },
            )
        } catch (e: Exception) {
            clearBiometricData()
            result.error("BIO_ERROR", e.message ?: "Biometric setup failed.", null)
        }
    }

    private fun loadPasswordWithBiometrics(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P || !hasBiometricKey()) {
            result.error("NOT_CONFIGURED", "Biometric unlock is not set up.", null)
            return
        }
        try {
            val json = JSONObject(bioFile().readText())
            val iv = Base64.decode(json.getString("iv"), Base64.NO_WRAP)
            val ct = Base64.decode(json.getString("ct"), Base64.NO_WRAP)
            val key = loadKeyStore().getKey(KEY_ALIAS, null) as? SecretKey
            if (key == null) {
                clearBiometricData()
                result.error("KEY_INVALIDATED", "Biometric key missing. Unlock with password.", null)
                return
            }
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))

            val prompt = BiometricPrompt.Builder(this)
                .setTitle("Unlock dexd mobile wallet")
                .setSubtitle("Verify your identity to unlock")
                .setNegativeButton("Use password", mainExecutor) { _, _ ->
                    result.success(null)
                }
                .build()

            var replied = false
            prompt.authenticate(
                BiometricPrompt.CryptoObject(cipher),
                CancellationSignal(),
                mainExecutor,
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(authResult: BiometricPrompt.AuthenticationResult) {
                        if (replied) return
                        replied = true
                        try {
                            val activeCipher = authResult.cryptoObject?.cipher
                                ?: throw IllegalStateException("Missing crypto cipher")
                            val plain = String(activeCipher.doFinal(ct), Charsets.UTF_8)
                            result.success(plain)
                        } catch (e: Exception) {
                            result.error("DECRYPT_FAILED", e.message ?: "Failed to unlock with biometrics.", null)
                        }
                    }

                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                        if (replied) return
                        replied = true
                        result.success(null)
                    }
                },
            )
        } catch (_: KeyPermanentlyInvalidatedException) {
            clearBiometricData()
            result.error(
                "KEY_INVALIDATED",
                "Biometrics changed on this device. Unlock with your password and re-enable biometrics.",
                null,
            )
        } catch (e: Exception) {
            result.error("BIO_ERROR", e.message ?: "Biometric unlock failed.", null)
        }
    }
}
