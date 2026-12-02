package dev.cyhm

import android.content.Context
import android.media.MediaRecorder
import java.io.File

/**
 * Records one clip at a time as 16 kHz mono AAC in an MPEG-4 file, which the
 * server maps from `audio/mp4` to m4a. Used by the bubble and the Read screen.
 */
class ClipRecorder(private val context: Context, val file: File) {
    private var recorder: MediaRecorder? = null
    private var startedAt = 0L

    val recording get() = recorder != null

    /** Starts recording over [file]. Throws if the microphone can't be opened. */
    fun start() {
        file.delete()
        val recorder = MediaRecorder(context)
        try {
            // VOICE_RECOGNITION skips the noise suppression and gain control
            // tuned for calls, which can garble words for a transcriber.
            recorder.setAudioSource(MediaRecorder.AudioSource.VOICE_RECOGNITION)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioSamplingRate(16_000)
            recorder.setAudioChannels(1)
            recorder.setAudioEncodingBitRate(32_000)
            recorder.setOutputFile(file)
            recorder.prepare()
            recorder.start()
        } catch (error: Exception) {
            recorder.release()
            throw error
        }
        this.recorder = recorder
        startedAt = System.currentTimeMillis()
    }

    /**
     * Stops recording. True when [file] holds a clip worth sending: stop()
     * throws when nothing was captured, and a very short clip is a double tap.
     */
    fun stop(): Boolean {
        val recorder = this.recorder ?: return false
        this.recorder = null
        val stopped = runCatching { recorder.stop() }.isSuccess
        recorder.release()
        return stopped && System.currentTimeMillis() - startedAt >= MIN_RECORDING_MS
    }

    /** Stops and throws the clip away. */
    fun cancel() {
        stop()
        file.delete()
    }

    companion object {
        /** Shorter than this is a double tap, not speech. */
        const val MIN_RECORDING_MS = 400L
    }
}
