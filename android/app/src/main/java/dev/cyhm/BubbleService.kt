package dev.cyhm

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.media.MediaRecorder
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.ViewConfiguration
import android.view.WindowManager
import android.widget.TextView
import android.widget.Toast
import java.io.File
import java.util.concurrent.Executors
import kotlin.math.abs

/**
 * The floating dictation button. Tap to record, tap again to send the clip to
 * the server and type the result into the focused field.
 *
 * It is a foreground service of type microphone, started from the app's own
 * screen: Android only lets a service use the microphone if it was started
 * while the app was visible, and it keeps that right afterwards, which is what
 * lets a tap on the bubble record over any other app.
 */
class BubbleService : Service() {

    private enum class State { IDLE, RECORDING, SENDING, ERROR }

    private lateinit var settings: Settings
    private lateinit var windows: WindowManager
    private lateinit var bubble: TextView
    private lateinit var layout: WindowManager.LayoutParams
    private val main = Handler(Looper.getMainLooper())
    private val network = Executors.newSingleThreadExecutor()

    private var state = State.IDLE
    private var recorder: MediaRecorder? = null
    private var startedAt = 0L
    private val clip by lazy { File(cacheDir, "clip.m4a") }
    private val stopAtLimit = Runnable { if (state == State.RECORDING) stopAndSend() }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        settings = Settings(this)
        windows = getSystemService(WindowManager::class.java)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopSelf()
            return START_NOT_STICKY
        }
        startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
        if (!::bubble.isInitialized) showBubble()
        running = true
        // Not sticky: if Android kills it, a restart from the background
        // would not be allowed to record, so it waits to be started again.
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        running = false
        main.removeCallbacks(stopAtLimit)
        recorder?.let { runCatching { it.stop() }; it.release() }
        recorder = null
        if (::bubble.isInitialized) runCatching { windows.removeView(bubble) }
        network.shutdownNow()
        super.onDestroy()
    }

    private fun dp(value: Float) =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value, resources.displayMetrics).toInt()

    private fun showBubble() {
        bubble = TextView(this).apply {
            gravity = Gravity.CENTER
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
            setTextColor(0xFF1D2021.toInt())
            elevation = dp(6f).toFloat()
        }
        val size = dp(56f)
        // Not focusable: the field being dictated into must keep focus.
        layout = WindowManager.LayoutParams(
            size, size,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = settings.bubbleX
            y = settings.bubbleY
        }
        bubble.setOnTouchListener(DragOrTap())
        windows.addView(bubble, layout)
        render()
    }

    /** Moves the bubble when dragged; a touch that barely moves is a tap. */
    private inner class DragOrTap : android.view.View.OnTouchListener {
        private val slop = ViewConfiguration.get(this@BubbleService).scaledTouchSlop
        private var downX = 0f
        private var downY = 0f
        private var startX = 0
        private var startY = 0
        private var dragging = false

        override fun onTouch(view: android.view.View, event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX; downY = event.rawY
                    startX = layout.x; startY = layout.y
                    dragging = false
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downX
                    val dy = event.rawY - downY
                    if (!dragging && (abs(dx) > slop || abs(dy) > slop)) dragging = true
                    if (dragging) {
                        layout.x = startX + dx.toInt()
                        layout.y = startY + dy.toInt()
                        windows.updateViewLayout(bubble, layout)
                    }
                }
                MotionEvent.ACTION_UP -> {
                    if (dragging) {
                        settings.bubbleX = layout.x
                        settings.bubbleY = layout.y
                    } else {
                        view.performClick()
                        onTap()
                    }
                }
            }
            return true
        }
    }

    private fun onTap() {
        when (state) {
            State.IDLE, State.ERROR -> startRecording()
            State.RECORDING -> stopAndSend()
            State.SENDING -> toast("Still sending the last clip")
        }
    }

    private fun startRecording() {
        clip.delete()
        val recorder = MediaRecorder(this)
        try {
            // VOICE_RECOGNITION skips the noise suppression and gain control
            // tuned for calls, which can garble words for a transcriber.
            recorder.setAudioSource(MediaRecorder.AudioSource.VOICE_RECOGNITION)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioSamplingRate(16_000)
            recorder.setAudioChannels(1)
            recorder.setAudioEncodingBitRate(32_000)
            recorder.setOutputFile(clip)
            recorder.prepare()
            recorder.start()
        } catch (error: Exception) {
            recorder.release()
            Log.w(TAG, "cannot record", error)
            fail("Cannot record: ${error.message ?: error.javaClass.simpleName}")
            return
        }
        this.recorder = recorder
        startedAt = System.currentTimeMillis()
        main.postDelayed(stopAtLimit, MAX_RECORDING_MS)
        state = State.RECORDING
        bubble.performHapticFeedback(HapticFeedbackConstants.CONFIRM)
        render()
    }

    private fun stopAndSend() {
        main.removeCallbacks(stopAtLimit)
        val recorder = this.recorder ?: return
        this.recorder = null
        val stopped = runCatching { recorder.stop() }.isSuccess
        recorder.release()
        bubble.performHapticFeedback(HapticFeedbackConstants.CONFIRM)
        // stop() throws when nothing was captured, as for a double tap.
        if (!stopped || System.currentTimeMillis() - startedAt < MIN_RECORDING_MS) {
            state = State.IDLE
            render()
            return
        }
        state = State.SENDING
        render()
        network.execute {
            val result = runCatching { Api(settings).dictate(clip) }
            main.post { finish(result) }
        }
    }

    private fun finish(result: Result<Dictation>) {
        val dictation = result.getOrElse { error ->
            Log.w(TAG, "dictation failed", error)
            // The clip stays in the cache, so it can be retried once that exists.
            fail(error.message ?: error.javaClass.simpleName)
            return
        }
        state = State.IDLE
        render()
        val text = dictation.text.trim()
        if (text.isEmpty()) {
            toast("No speech heard")
            return
        }
        when (InsertService.instance?.insert(text)) {
            InsertService.Result.INSERTED, InsertService.Result.PASTED -> {}
            InsertService.Result.NO_FIELD -> copy(text, "No text field is focused")
            null -> copy(text, "Turn on cyhm in Accessibility settings to type it")
        }
    }

    private fun copy(text: String, why: String) {
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("dictation", text))
        toast("$why; copied instead")
    }

    private fun fail(message: String) {
        state = State.ERROR
        render()
        toast(message)
    }

    private fun toast(message: String) = Toast.makeText(this, message, Toast.LENGTH_LONG).show()

    private fun render() {
        val (color, label) = when (state) {
            State.IDLE -> 0xFF8EC07C.toInt() to "🎙"
            State.RECORDING -> 0xFFFB4934.toInt() to "■"
            State.SENDING -> 0xFFFABD2F.toInt() to "…"
            State.ERROR -> 0xFFA89984.toInt() to "!"
        }
        bubble.text = label
        bubble.background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(color)
        }
        // Mostly see-through while idle, so it does not hide what is under it.
        bubble.alpha = if (state == State.IDLE) 0.75f else 1f
    }

    private fun notification(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Dictation bubble", NotificationManager.IMPORTANCE_LOW)
        )
        val stop = PendingIntent.getService(
            this, 0, Intent(this, BubbleService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentTitle("Dictation bubble is on")
            .setContentText("Tap the bubble to dictate into the focused field")
            .setContentIntent(open)
            .addAction(Notification.Action.Builder(null, "Hide bubble", stop).build())
            .setOngoing(true)
            .build()
    }

    companion object {
        private const val TAG = "cyhm"
        private const val CHANNEL = "bubble"
        private const val NOTIFICATION_ID = 1
        private const val ACTION_STOP = "dev.cyhm.STOP"
        private const val MAX_RECORDING_MS = 5 * 60 * 1000L
        /** Shorter than this is a double tap, not speech. */
        private const val MIN_RECORDING_MS = 400L

        @Volatile
        var running = false
            private set

        fun stop(context: Context) {
            context.startService(Intent(context, BubbleService::class.java).setAction(ACTION_STOP))
        }
    }
}
