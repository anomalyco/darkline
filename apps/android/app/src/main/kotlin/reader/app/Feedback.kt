package reader.app

import android.app.ActivityManager
import android.app.NotificationManager
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.SoundPool
import android.media.ToneGenerator
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.HapticFeedbackConstants
import android.view.View
import kotlin.concurrent.thread

/**
 * The app's one sound and its haptics (Settings ▸ Sounds and haptics). The sound is a soft
 * felt-marimba note when Auto-capture adds a page. It plays only with the app in front, at most
 * once a second, and not in silent or vibrate mode or under Do Not Disturb. Haptics are the system's own feedback
 * constants, never patterns of ours, so the system's touch feedback setting applies to them too.
 * Nothing loads until the scanner opens with sounds on. The switches are read off the main thread
 * first ([warm]), so reading them afterwards doesn't touch the disk.
 */
object Feedback {
    /**
     * Settings' store and its keys (the desktop and iOS use the same keys). A key that isn't set is
     * on, but Play sounds: off until switched on in Settings (the owner's call: the apps make no
     * sound unless asked).
     */
    const val PREFS = "feedback"
    const val SOUNDS = "sounds"
    const val SOUND_PAGE_ADDED = "sound-page-added"
    const val HAPTICS = "haptics"
    /** Settings ▸ Sounds ▸ Script beeps: a document's `app.beep`, only while Play sounds is on. */
    const val SOUND_BEEP = "sound-beep"

    @Volatile private var pool: SoundPool? = null
    @Volatile private var pageAdded = 0
    @Volatile private var ready = false
    private var last = 0L

    private fun on(context: Context, key: String, unset: Boolean = true) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(key, unset)

    private fun soundOn(context: Context) = on(context, SOUNDS, unset = false) && on(context, SOUND_PAGE_ADDED)

    /** An activity opened: the switches read into memory on a thread of their own. */
    fun warm(context: Context) {
        val app = context.applicationContext
        thread(name = "feedback switches") { app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).all }
    }

    /**
     * A haptic, unless Haptics is off or the phone is in silent mode. performHapticFeedback (no flags)
     * leaves it to the system's touch feedback setting, and says whether it vibrated.
     */
    fun haptic(view: View, constant: Int) {
        if (!on(view.context, HAPTICS)) {
            Log.i(TAG, "haptic $constant skipped: Haptics off")
            return
        }
        if (view.context.getSystemService(AudioManager::class.java)?.ringerMode == AudioManager.RINGER_MODE_SILENT) {
            Log.i(TAG, "haptic $constant skipped: silent mode")
            return
        }
        Log.i(TAG, "haptic $constant: " + if (view.performHapticFeedback(constant)) "performed" else "not performed (the system's setting)")
    }

    /** A page let go of in a new place: the end of the long press that picked it up. */
    fun dropped(view: View) {
        if (Build.VERSION.SDK_INT >= 30) haptic(view, HapticFeedbackConstants.GESTURE_END)
    }

    /** The scanner opened: the note loaded, if it may play. Off the main thread: it reads the sound's file. */
    fun prepare(context: Context) {
        if (pool != null || !soundOn(context)) return
        val attributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_ASSISTANCE_SONIFICATION).setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build()
        val p = SoundPool.Builder().setMaxStreams(1).setAudioAttributes(attributes).build()
        p.setOnLoadCompleteListener { _, _, status -> ready = status == 0 }
        pageAdded = p.load(context.applicationContext, R.raw.sound_page_added, 1)
        pool = p
    }

    /** Auto-capture added a page: a firm confirm, and the note. */
    fun pageAdded(view: View) {
        Log.i(TAG, "page added by Auto-capture")
        haptic(view, if (Build.VERSION.SDK_INT >= 30) HapticFeedbackConstants.CONFIRM else HapticFeedbackConstants.VIRTUAL_KEY)
        val c = view.context
        if (!soundOn(c)) return skipped("switched off")
        if (!quiet(c)) return skipped("in the background, silent or vibrate, or Do Not Disturb")
        val now = SystemClock.elapsedRealtime()
        if (now - last < GAP_MS) return skipped("under a second since the last")
        val p = pool ?: return skipped("not loaded")
        if (!ready) return skipped("not loaded")
        last = now
        Log.i(TAG, "sound page added: " + if (p.play(pageAdded, 1f, 1f, 0, 0, 1f) != 0) "played" else "didn't play")
    }

    /**
     * A document's script asked for a beep (`app.beep`): the system's short beep on the notification stream, only with
     * Play sounds and Script beeps on, the app in front with the ringer on and Do Not Disturb off, a second apart at most.
     */
    fun beep(context: Context) {
        if (!on(context, SOUNDS, unset = false) || !on(context, SOUND_BEEP)) return skipped("script beep switched off")
        if (!quiet(context)) return skipped("in the background, silent or vibrate, or Do Not Disturb")
        val now = SystemClock.elapsedRealtime()
        if (now - lastBeep < GAP_MS) return skipped("under a second since the last script beep")
        lastBeep = now
        val tone = runCatching { ToneGenerator(AudioManager.STREAM_NOTIFICATION, 60) }.getOrNull() ?: return skipped("no tone generator")
        tone.startTone(ToneGenerator.TONE_PROP_BEEP, 150)
        // Released once it's played (a generator holds a native audio track).
        Handler(Looper.getMainLooper()).postDelayed({ tone.release() }, 300)
        Log.i(TAG, "script beep played")
    }

    private var lastBeep = 0L

    private fun skipped(why: String) {
        Log.i(TAG, "sound skipped: $why")
    }

    /** Whether a sound may play now: the app in front, the ringer on, Do Not Disturb off. */
    private fun quiet(context: Context): Boolean {
        val front = ActivityManager.RunningAppProcessInfo().also { ActivityManager.getMyMemoryState(it) }.importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
        val ringer = context.getSystemService(AudioManager::class.java)?.ringerMode == AudioManager.RINGER_MODE_NORMAL
        val dnd = context.getSystemService(NotificationManager::class.java)?.currentInterruptionFilter.let { it != null && it != NotificationManager.INTERRUPTION_FILTER_ALL && it != NotificationManager.INTERRUPTION_FILTER_UNKNOWN }
        return front && ringer && !dnd
    }

    /** The least time between two sounds. */
    private const val GAP_MS = 1000L
    private const val TAG = "Feedback"
}
