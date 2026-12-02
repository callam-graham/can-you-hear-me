package dev.cyhm

import android.accessibilityservice.AccessibilityService
import android.content.ClipData
import android.content.ClipboardManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo

/**
 * Puts dictated text into whatever field has focus in any app. This is the
 * only way an app that is not the keyboard can type into other apps.
 */
class InsertService : AccessibilityService() {

    private val main = Handler(Looper.getMainLooper())
    private val check = Runnable { setTyping(typingNow()) }

    override fun onServiceConnected() {
        instance = this
        main.post(check)
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        main.removeCallbacks(check)
        setTyping(false)
        super.onDestroy()
    }

    /**
     * Focus moves and windows (the keyboard among them) come and go. Events
     * arrive in bursts while an app or the keyboard animates in, so they are
     * coalesced into one look at the screen once it settles.
     */
    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        main.removeCallbacks(check)
        main.postDelayed(check, SETTLE_MS)
    }

    /**
     * True when the keyboard is on screen for an editable field that is not a
     * password. The keyboard is part of the test because many apps leave a
     * field focused after the keyboard is put away, when the user is reading,
     * not typing.
     */
    private fun typingNow(): Boolean {
        val keyboard = runCatching { windows.any { it.type == AccessibilityWindowInfo.TYPE_INPUT_METHOD } }
            .getOrDefault(false)
        if (!keyboard) return false
        val field = findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return false
        return field.isEditable && !field.isPassword
    }

    override fun onInterrupt() {}

    /** How the text got in, or didn't. */
    enum class Result { INSERTED, PASTED, NO_FIELD }

    /**
     * Inserts [text] at the cursor of the focused field, replacing any
     * selection. Setting the text directly comes first: pasting would need the
     * clipboard, and the previous clipboard cannot be put back, since Android
     * only lets the focused app or the keyboard read it.
     */
    fun insert(text: String): Result {
        val field = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
            ?: return Result.NO_FIELD
        if (!field.isEditable || field.isPassword) return Result.NO_FIELD

        // A field that is empty reports its hint as its text.
        val current = if (field.isShowingHintText) "" else field.text?.toString() ?: ""
        var start = field.textSelectionStart
        var end = field.textSelectionEnd
        if (start < 0 || end < 0 || start > current.length || end > current.length) {
            start = current.length
            end = current.length
        }
        val (from, to) = minOf(start, end) to maxOf(start, end)
        val joined = joinAtCursor(current.substring(0, from), text, current.substring(to))
        val updated = joined.first
        val arguments = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, updated)
        }
        if (field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, arguments)) {
            val cursor = joined.second
            val selection = Bundle().apply {
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, cursor)
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, cursor)
            }
            field.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, selection)
            return Result.INSERTED
        }

        // Some fields (often in web views) refuse SET_TEXT but accept a paste.
        val clipboard = getSystemService(ClipboardManager::class.java)
        clipboard.setPrimaryClip(ClipData.newPlainText("dictation", text))
        return if (field.performAction(AccessibilityNodeInfo.ACTION_PASTE)) Result.PASTED else Result.NO_FIELD
    }

    companion object {
        private const val SETTLE_MS = 150L

        /** Set while the user has the service switched on in Accessibility settings. */
        @Volatile
        var instance: InsertService? = null
            private set

        /** Whether the user is typing into a field (see [typingNow]). Main thread only. */
        var typing = false
            private set

        /** Told on the main thread when [typing] changes; the bubble shows and hides with it. */
        var onTypingChanged: (() -> Unit)? = null

        private fun setTyping(now: Boolean) {
            if (typing == now) return
            typing = now
            onTypingChanged?.invoke()
        }
    }
}

/**
 * The field's new text and the cursor position after the insert. A space is
 * added between the dictation and a word right before the cursor, as a
 * keyboard would, so dictating sentence after sentence reads naturally.
 */
fun joinAtCursor(before: String, text: String, after: String): Pair<String, Int> {
    val gap = if (before.isNotEmpty() && !before.last().isWhitespace() && text.firstOrNull()?.isWhitespace() == false) " " else ""
    val inserted = gap + text
    return (before + inserted + after) to (before.length + inserted.length)
}
