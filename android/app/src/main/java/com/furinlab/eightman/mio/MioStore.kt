package com.furinlab.eightman.mio

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.core.content.edit
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONException
import org.json.JSONObject

/** The local draft doubles as a send receipt. Never retry an uncertain delivery on startup. */
data class Draft(val text: String = "", val uncertain: String? = null) {
    override fun toString() = "Draft(redacted)"
}

class MioStore(context: Context) {
    private val prefs = context.getSharedPreferences("mio_private", Context.MODE_PRIVATE)

    private companion object {
        const val ALIAS = "mio.session.v1"
        const val ACCOUNT = "connection"
        const val DRAFT = "draft"
        const val IV_BYTES = 12

        @Synchronized
        fun key(): SecretKey {
            val vault = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            (vault.getKey(ALIAS, null) as? SecretKey)?.let { return it }
            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            generator.init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            return generator.generateKey()
        }
    }

    private fun <T> guarded(block: () -> T): T = try {
        block()
    } catch (_: GeneralSecurityException) {
        throw IOException("Keystore unavailable")
    } catch (_: java.security.ProviderException) {
        throw IOException("Keystore unavailable")
    } catch (_: JSONException) {
        throw IOException("Invalid local data")
    } catch (_: IllegalArgumentException) {
        throw IOException("Invalid local data")
    }

    private fun encrypt(name: String, data: JSONObject): String = guarded {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key())
        cipher.updateAAD(name.encodeToByteArray())
        val bytes = cipher.iv + cipher.doFinal(data.toString().encodeToByteArray())
        Base64.encodeToString(bytes, Base64.NO_WRAP)
    }

    private fun read(name: String): JSONObject? = guarded {
        val item = prefs.getString(name, null) ?: return@guarded null
        val bytes = Base64.decode(item, Base64.NO_WRAP)
        require(bytes.size >= IV_BYTES + 16)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, bytes, 0, IV_BYTES))
        cipher.updateAAD(name.encodeToByteArray())
        JSONObject(cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES).decodeToString())
    }

    fun account(): Account? = guarded {
        read(ACCOUNT)?.let { Account(it.getString("base"), it.getString("token"), it.getString("subject")) }
    }

    fun connect(account: Account) {
        val obj = JSONObject().put("base", account.base).put("token", account.token).put("subject", account.subject)
        val saved = prefs.edit().clear().putString(ACCOUNT, encrypt(ACCOUNT, obj)).commit()
        if (!saved) {
            prefs.edit { clear() }
            throw IOException("Connection not saved")
        }
    }

    fun draft(): Draft {
        val obj = read(DRAFT) ?: return Draft()
        return Draft(obj.optString("text"), obj.optString("uncertain").takeIf { it.isNotEmpty() })
    }

    fun saveDraft(value: Draft) {
        if (!prefs.contains(ACCOUNT)) return
        val edit = prefs.edit()
        if (value == Draft()) {
            edit.remove(DRAFT)
        } else {
            val obj = JSONObject().put("text", value.text).put("uncertain", value.uncertain)
            edit.putString(DRAFT, encrypt(DRAFT, obj))
        }
        if (!edit.commit()) throw IOException("Draft not saved")
    }

    fun disconnect() {
        val cleared = prefs.edit().clear().commit()
        if (!cleared) throw IOException("Connection not removed")
    }
}
