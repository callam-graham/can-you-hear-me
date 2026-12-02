package dev.cyhm

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Server address, bearer token, and the name this phone gives itself in the
 * server's history.
 *
 * The token is encrypted with an AES key that lives in the Android Keystore
 * and never leaves it, so a copy of the app's files alone does not reveal it.
 * (androidx's EncryptedSharedPreferences did this, but it is deprecated, and
 * it would be the app's only library.)
 */
class Settings(context: Context) {
    private val prefs = context.getSharedPreferences("settings", Context.MODE_PRIVATE)

    var serverUrl: String
        get() = prefs.getString("server_url", DEFAULT_SERVER) ?: DEFAULT_SERVER
        set(value) = prefs.edit().putString("server_url", value.trim().trimEnd('/')).apply()

    var client: String
        get() = prefs.getString("client", "phone") ?: "phone"
        set(value) = prefs.edit().putString("client", value.trim()).apply()

    var token: String
        get() = prefs.getString("token", null)?.let(::decrypt) ?: ""
        set(value) = prefs.edit().putString("token", encrypt(value.trim())).apply()

    /** Where the bubble was last left, so it comes back there. */
    var bubbleX: Int
        get() = prefs.getInt("bubble_x", 0)
        set(value) = prefs.edit().putInt("bubble_x", value).apply()
    var bubbleY: Int
        get() = prefs.getInt("bubble_y", 400)
        set(value) = prefs.edit().putInt("bubble_y", value).apply()

    /** Show the bubble only while the keyboard is up for a text field. */
    var bubbleOnlyWhenTyping: Boolean
        get() = prefs.getBoolean("bubble_only_when_typing", true)
        set(value) = prefs.edit().putBoolean("bubble_only_when_typing", value).apply()

    private fun key(): SecretKey {
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        (store.getKey(KEY_ALIAS, null) as? SecretKey)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return generator.generateKey()
    }

    private fun encrypt(plain: String): String {
        val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key()) }
        val sealed = cipher.iv + cipher.doFinal(plain.toByteArray())
        return Base64.encodeToString(sealed, Base64.NO_WRAP)
    }

    /** Empty when the stored value cannot be read (say, the key was wiped). */
    private fun decrypt(stored: String): String = try {
        val sealed = Base64.decode(stored, Base64.NO_WRAP)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, sealed, 0, IV_BYTES))
        String(cipher.doFinal(sealed, IV_BYTES, sealed.size - IV_BYTES))
    } catch (error: Exception) {
        ""
    }

    companion object {
        /** The homelab `dictate` container, over Tailscale. */
        const val DEFAULT_SERVER = "http://100.64.0.42:8177"
        private const val KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "cyhm-token"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val IV_BYTES = 12
    }
}
