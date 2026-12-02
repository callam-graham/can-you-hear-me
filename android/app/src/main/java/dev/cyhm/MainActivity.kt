package dev.cyhm

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.net.Uri
import android.os.Bundle
import android.provider.Settings as AndroidSettings
import android.text.InputType
import android.util.TypedValue
import android.view.ViewGroup
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.File
import java.util.concurrent.Executors
import org.json.JSONObject

/**
 * Settings, the permissions the bubble needs, and the switch that starts it.
 * Built in code rather than XML layouts: it is one plain screen.
 */
class MainActivity : Activity() {

    private lateinit var settings: Settings
    private lateinit var server: EditText
    private lateinit var token: EditText
    private lateinit var client: EditText
    private lateinit var status: TextView
    private lateinit var checklist: TextView
    private lateinit var bubbleButton: Button
    private val network = Executors.newSingleThreadExecutor()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        settings = Settings(this)
        importSetupFile()

        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = dp(20)
            setPadding(pad, pad, pad, pad)
        }
        fun heading(text: String) = column.addView(TextView(this).apply {
            this.text = text
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTypeface(typeface, Typeface.BOLD)
            setPadding(0, dp(16), 0, dp(4))
        })
        fun field(hint: String, value: String, type: Int) = EditText(this).apply {
            this.hint = hint
            setText(value)
            inputType = type
            column.addView(this)
        }
        fun button(text: String, onClick: () -> Unit) = Button(this).apply {
            this.text = text
            setOnClickListener { onClick() }
            column.addView(this)
        }

        heading("Server")
        server = field("http://100.64.0.42:8177", settings.serverUrl, InputType.TYPE_TEXT_VARIATION_URI)
        token = field("Bearer token", "", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
        token.hint = if (settings.token.isEmpty()) "Bearer token" else "Token saved (type to replace)"
        client = field("Name in the server's history", settings.client, InputType.TYPE_CLASS_TEXT)
        button("Save and test connection") { saveAndTest() }
        status = TextView(this).also { column.addView(it) }

        heading("Permissions")
        checklist = TextView(this).also { column.addView(it) }
        button("Allow microphone") { requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1) }
        button("Allow notifications") { requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 2) }
        button("Allow drawing over other apps") {
            startActivity(Intent(AndroidSettings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:$packageName")))
        }
        button("Open Accessibility settings") {
            startActivity(Intent(AndroidSettings.ACTION_ACCESSIBILITY_SETTINGS))
        }

        heading("Training")
        button("Read passages aloud") { startActivity(Intent(this, ReadActivity::class.java)) }
        column.addView(TextView(this).apply {
            text = "Reads the server's script, so a speech-to-text model can be tuned to your voice."
        })

        heading("Bubble")
        bubbleButton = button("Show bubble") { toggleBubble() }
        column.addView(CheckBox(this).apply {
            text = "Only while typing (needs the accessibility service)"
            isChecked = settings.bubbleOnlyWhenTyping
            setOnCheckedChangeListener { _, checked -> settings.bubbleOnlyWhenTyping = checked }
        })
        column.addView(TextView(this).apply {
            text = "The bubble stays on top of other apps; with \"only while typing\", just while the " +
                "keyboard is up for a text field. Tap it to record, tap again to type the text into the " +
                "focused field. Drag it to move it. Hide it from its notification."
        })

        setContentView(ScrollView(this).apply {
            addView(column, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
        })
    }

    override fun onResume() {
        super.onResume()
        refresh()
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        refresh()
    }

    override fun onDestroy() {
        network.shutdownNow()
        super.onDestroy()
    }

    private fun dp(value: Int) =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value.toFloat(), resources.displayMetrics).toInt()

    private fun granted(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private fun refresh() {
        fun line(ok: Boolean, text: String) = (if (ok) "✓  " else "✗  ") + text
        checklist.text = listOf(
            line(granted(Manifest.permission.RECORD_AUDIO), "Microphone"),
            line(granted(Manifest.permission.POST_NOTIFICATIONS), "Notifications (for the bubble's notification)"),
            line(AndroidSettings.canDrawOverlays(this), "Draw over other apps"),
            line(InsertService.instance != null, "Accessibility: cyhm dictation (to type the text)"),
        ).joinToString("\n")
        bubbleButton.text = if (BubbleService.running) "Hide bubble" else "Show bubble"
    }

    private fun save() {
        settings.serverUrl = server.text.toString()
        if (token.text.isNotBlank()) {
            settings.token = token.text.toString()
            token.setText("")
            token.hint = "Token saved (type to replace)"
        }
        settings.client = client.text.toString()
    }

    private fun saveAndTest() {
        save()
        val url = settings.serverUrl
        val warning = if (url.startsWith("http://") && !isTailscale(url)) {
            "\nWarning: this is plain HTTP outside Tailscale, so the token and your words cross the network unencrypted."
        } else ""
        status.text = "Testing…"
        network.execute {
            val result = runCatching { Api(settings).health() }
            runOnUiThread {
                status.text = result.fold(
                    { "Connected to $url$warning" },
                    { "Cannot reach $url: ${it.message}$warning" },
                )
            }
        }
    }

    private fun toggleBubble() {
        if (BubbleService.running) {
            BubbleService.stop(this)
            bubbleButton.postDelayed({ refresh() }, 300)
            return
        }
        when {
            !granted(Manifest.permission.RECORD_AUDIO) -> status.text = "Allow the microphone first."
            !AndroidSettings.canDrawOverlays(this) -> status.text = "Allow drawing over other apps first."
            settings.token.isEmpty() -> status.text = "Save the server's token first."
            else -> {
                // Started from this visible screen, so the service may record later.
                startForegroundService(Intent(this, BubbleService::class.java))
                bubbleButton.postDelayed({ refresh() }, 300)
            }
        }
    }

    /**
     * Reads `files/setup.json` ({"server", "token", "client"}, all optional)
     * once and deletes it. It lets a debug build be set up over adb without
     * typing the token on the phone:
     * `adb shell "run-as dev.cyhm sh -c 'cat > files/setup.json'" < setup.json`.
     * Only `run-as` on a debuggable build, or the app itself, can write there.
     */
    private fun importSetupFile() {
        val file = File(filesDir, "setup.json")
        if (!file.exists()) return
        runCatching {
            val setup = JSONObject(file.readText())
            setup.optString("server").ifEmpty { null }?.let { settings.serverUrl = it }
            setup.optString("token").ifEmpty { null }?.let { settings.token = it }
            setup.optString("client").ifEmpty { null }?.let { settings.client = it }
        }
        file.delete()
    }
}
