package com.gentv.tv;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.os.Build;
import android.os.Bundle;
import androidx.multidex.MultiDex;

/** Process-wide startup for the TV home screen. No analytics, advertising or crash-reporting SDKs are started. */
public final class GenTVApp extends Application implements Application.ActivityLifecycleCallbacks {
    private boolean aerialCleanupStarted;

    @Override protected void attachBaseContext(Context base) {
        super.attachBaseContext(base);
        MultiDex.install(this);
    }

    @Override public void onCreate() {
        super.onCreate();
        if (Build.VERSION.SDK_INT >= 30 && BootThaw.isCurrentProcess()) return;
        TvScreen.initialize(this);
        LegacyTrust.install(this);
        TvHttp.initialize(this);
        registerActivityLifecycleCallbacks(this);
        if (CompatApi.userUnlocked(CompatApi.service(this, android.os.UserManager.class))) {
            NewBadges.get(this);   // Start loading the local badge preferences before opening Control Center.
        }
        startAerialCleanup();
    }

    /** Reclaim old screensaver and gallery videos once credential-encrypted storage is readable. */
    private void startAerialCleanup() {
        if (aerialCleanupStarted
                || !CompatApi.userUnlocked(CompatApi.service(this, android.os.UserManager.class))) return;
        aerialCleanupStarted = true;
        Thread cacheCleanup = new Thread(() -> {
            ApkInstaller.clearCopies(this);
            try { new AerialCache(this).trim(); }
            catch (java.io.IOException | RuntimeException failure) {
                android.util.Log.w("GenTV.Aerial", "Cannot trim screensaver cache", failure);
            }
        }, "GenTV-aerial-cleanup");
        cacheCleanup.setDaemon(true);
        cacheCleanup.start();
    }

    @Override public void onActivityResumed(Activity a) {
        startAerialCleanup();
    }

    @Override public void onActivityPaused(Activity a) {
        FocusBoundaryMotion.clear(a.getWindow());
    }

    @Override public void onActivityCreated(Activity a, Bundle b) { FocusBoundaryMotion.install(a.getWindow(), a); }

    @Override public void onActivityStarted(Activity a) { }

    @Override public void onActivityStopped(Activity a) { }

    @Override public void onActivitySaveInstanceState(Activity a, Bundle b) { }

    @Override public void onActivityDestroyed(Activity a) { FocusBoundaryMotion.clear(a.getWindow()); }
}
