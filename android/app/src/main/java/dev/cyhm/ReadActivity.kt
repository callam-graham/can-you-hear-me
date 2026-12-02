package dev.cyhm

import android.app.Activity
import android.graphics.Typeface
import android.os.Bundle
import android.util.Log
import android.util.TypedValue
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.File
import java.util.concurrent.Executors
import kotlin.math.roundToInt

/**
 * Reads the server's script aloud, one passage at a time, to collect clips
 * whose exact words are known: the training data for a speech-to-text model
 * tuned to this voice. Passages not yet recorded come first.
 */
class ReadActivity : Activity() {

    private enum class State { LOADING, READY, RECORDING, SENDING, DONE, ERROR }

    private lateinit var settings: Settings
    private lateinit var progress: TextView
    private lateinit var passageView: TextView
    private lateinit var result: TextView
    private lateinit var primary: Button
    private lateinit var secondary: Button
    private val network = Executors.newSingleThreadExecutor()
    private val recorder by lazy { ClipRecorder(this, File(cacheDir, "reading.m4a")) }

    private var state = State.LOADING
    private var passages = emptyList<Passage>()
    private var index = 0
    private var recordedNow = 0
    private var last: Reading? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        settings = Settings(this)
        // Reading takes a while; the screen should not go dark mid-passage.
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = dp(20)
            setPadding(pad, pad, pad, pad)
        }
        progress = TextView(this).also { column.addView(it) }
        passageView = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 24f)
            setTypeface(typeface, Typeface.BOLD)
            setPadding(0, dp(24), 0, dp(24))
            setLineSpacing(0f, 1.2f)
            column.addView(this)
        }
        primary = Button(this).apply { setOnClickListener { onPrimary() }; column.addView(this) }
        secondary = Button(this).apply { setOnClickListener { onSecondary() }; column.addView(this) }
        result = TextView(this).apply { setPadding(0, dp(16), 0, 0); column.addView(this) }
        column.addView(TextView(this).apply {
            setPadding(0, dp(24), 0, 0)
            text = "Read each passage exactly as written, at your normal dictating pace. " +
                "If you stumble or say a different word, press \"I misread it\": that recording " +
                "is marked so training skips it, and you can read it again."
        })
        setContentView(ScrollView(this).apply {
            addView(column, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
        })
        load()
    }

    override fun onPause() {
        // Leaving mid-passage drops the clip rather than sending half a reading.
        if (state == State.RECORDING) {
            recorder.cancel()
            state = State.READY
            render()
        }
        super.onPause()
    }

    override fun onDestroy() {
        network.shutdownNow()
        super.onDestroy()
    }

    private fun dp(value: Int) =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value.toFloat(), resources.displayMetrics).toInt()

    private fun load() {
        state = State.LOADING
        render()
        network.execute {
            val loaded = runCatching { Api(settings).script() }
            runOnUiThread {
                loaded.fold(
                    { all ->
                        // Unrecorded passages first, each group in script order.
                        passages = all.filter { it.recorded == 0 } + all.filter { it.recorded > 0 }
                        index = 0
                        state = State.READY
                        result.text = ""
                    },
                    { error -> showError("Cannot load the script: ${error.message}") },
                )
                render()
            }
        }
    }

    private fun onPrimary() {
        when (state) {
            State.READY -> startRecording()
            State.RECORDING -> stopAndSend()
            State.DONE -> next()
            State.ERROR -> if (passages.isEmpty()) load() else startRecording()
            State.LOADING, State.SENDING -> {}
        }
    }

    private fun onSecondary() {
        when (state) {
            State.READY, State.ERROR -> next()
            State.RECORDING -> {
                recorder.cancel()
                state = State.READY
                render()
            }
            State.DONE -> misread()
            State.LOADING, State.SENDING -> {}
        }
    }

    private fun startRecording() {
        try {
            recorder.start()
        } catch (error: Exception) {
            Log.w(TAG, "cannot record", error)
            showError("Cannot record: ${error.message ?: error.javaClass.simpleName}")
            return
        }
        result.text = ""
        state = State.RECORDING
        render()
    }

    private fun stopAndSend() {
        if (!recorder.stop()) {
            state = State.READY
            render()
            return
        }
        state = State.SENDING
        render()
        val passage = passages[index]
        network.execute {
            val sent = runCatching { Api(settings).reading(passage, recorder.file) }
            runOnUiThread {
                sent.fold(
                    { reading ->
                        last = reading
                        recordedNow++
                        state = State.DONE
                        result.text = describe(reading)
                    },
                    { error ->
                        Log.w(TAG, "reading failed", error)
                        showError("Not saved: ${error.message}. Record it again to retry.")
                    },
                )
                render()
            }
        }
    }

    private fun describe(reading: Reading): String {
        val percent = (reading.wer * 100).roundToInt()
        val verdict = if (percent == 0) "It heard every word." else "$percent% of the words differ."
        return "Saved. The current model heard:\n\"${reading.heard}\"\n$verdict"
    }

    /** Marks the last recording as misread and offers the same passage again. */
    private fun misread() {
        val reading = last ?: return
        state = State.SENDING
        render()
        network.execute {
            val marked = runCatching { Api(settings).misread(reading) }
            runOnUiThread {
                marked.fold(
                    {
                        last = null
                        recordedNow--
                        state = State.READY
                        result.text = "Marked as misread. Read it again when you're ready."
                    },
                    { error -> showError("Could not mark it: ${error.message}") },
                )
                render()
            }
        }
    }

    private fun next() {
        last = null
        result.text = ""
        index = (index + 1) % passages.size.coerceAtLeast(1)
        state = State.READY
        render()
    }

    private fun showError(message: String) {
        state = State.ERROR
        result.text = message
    }

    private fun render() {
        val passage = passages.getOrNull(index)
        val left = passages.count { it.recorded == 0 }
        progress.text = when {
            passage == null -> ""
            else -> "Passage ${index + 1} of ${passages.size} · $left not yet recorded when loaded · " +
                "$recordedNow recorded now"
        }
        passageView.text = when {
            state == State.LOADING -> "Loading the script…"
            passage == null -> "The server has no passages."
            else -> passage.text
        }
        val (first, second) = when (state) {
            State.LOADING -> "Loading…" to null
            State.READY -> "Record" to "Skip"
            State.RECORDING -> "Stop and save" to "Cancel"
            State.SENDING -> "Sending…" to null
            State.DONE -> "Next passage" to "I misread it"
            State.ERROR -> (if (passages.isEmpty()) "Try again" else "Record") to
                (if (passages.isEmpty()) null else "Skip")
        }
        primary.text = first
        primary.isEnabled = state != State.LOADING && state != State.SENDING && passage != null ||
            (state == State.ERROR && passages.isEmpty())
        secondary.text = second ?: ""
        secondary.visibility = if (second == null) android.view.View.GONE else android.view.View.VISIBLE
    }

    companion object {
        private const val TAG = "cyhm"
    }
}
