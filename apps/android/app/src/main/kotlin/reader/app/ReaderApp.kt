package reader.app

import android.app.Application
import android.content.pm.ApplicationInfo
import android.os.StrictMode
import android.util.Log
import androidx.camera.camera2.Camera2Config
import androidx.camera.core.CameraSelector
import androidx.camera.core.CameraXConfig

class ReaderApp : Application(), CameraXConfig.Provider {
    override fun onCreate() {
        super.onCreate()
        // Built-in formats the person switched off (new formats start on), before any file opens:
        // the registry is process-wide, so this is set once here and whenever Settings changes it.
        FormatPrefs.apply(this)
        // Debug builds stop at disk or network work on the main thread (JNI calls into the core
        // read the file, so they'd show up here too).
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            StrictMode.setThreadPolicy(StrictMode.ThreadPolicy.Builder().detectDiskReads().detectDiskWrites().detectNetwork().penaltyLog().build())
            StrictMode.setVmPolicy(StrictMode.VmPolicy.Builder().detectLeakedClosableObjects().detectActivityLeaks().penaltyLog().build())
        }
        // Settings ▸ Debug logs, when on: the process's log to a file, from a thread of its own.
        DebugLogs.resume(this)
        // Clips the last process wrote out for Save media…: gone, from a thread of their own.
        sweepMedia(this)
        // Copies of shared files a killed process left half made.
        Recents.sweepParts(this)
    }

    // The scanner uses the back camera alone: only it is opened and checked when the camera starts
    // (no wait on a front camera a device may not have).
    override fun getCameraXConfig(): CameraXConfig =
        CameraXConfig.Builder.fromConfig(Camera2Config.defaultConfig()).setAvailableCamerasLimiter(CameraSelector.DEFAULT_BACK_CAMERA).setMinimumLoggingLevel(Log.WARN).build()
}
