package dev.ferrodl.app;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.Bundle;

/**
 * Duenne Huelle um NativeActivity (die App selbst ist Rust):
 * nimmt per "Teilen" gesendete Links an und oeffnet das Teilen-Menue.
 */
public class MainActivity extends NativeActivity {
    private static String pending;
    /** Application-Context: bleibt gueltig, wenn die Activity geschlossen wird. */
    private static volatile Context appContext;
    /** Sichtbare Activity (fuer das Teilen-Menue), null wenn keine existiert. */
    private static volatile MainActivity current;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        appContext = getApplicationContext();
        current = this;
        // Android 13+: ohne Erlaubnis ist die Download-Benachrichtigung unsichtbar
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission("android.permission.POST_NOTIFICATIONS") != 0) {
            requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, 1);
        }
        if (savedInstanceState == null) {
            grab(getIntent());
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        current = this;
    }

    @Override
    protected void onDestroy() {
        if (current == this) current = null;
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        grab(intent);
    }

    private static synchronized void put(String s) {
        pending = pending == null ? s : pending + " " + s;
    }

    private static void grab(Intent i) {
        if (i == null) return;
        String action = i.getAction();
        if (Intent.ACTION_SEND.equals(action) || Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            CharSequence t = i.getCharSequenceExtra(Intent.EXTRA_TEXT);
            if (t != null) put(t.toString());
        } else if (Intent.ACTION_VIEW.equals(action) && i.getDataString() != null) {
            put(i.getDataString());
        }
    }

    /** Wird aus Rust abgefragt; liefert geteilten Text genau einmal. */
    public static synchronized String takeSharedText() {
        String s = pending;
        pending = null;
        return s;
    }

    /** Aus Rust: Hintergrund-Dienst je nach Anzahl laufender Downloads starten/stoppen. */
    public static void updateService(int active, String status) {
        Context c = appContext;
        if (c != null) DownloadService.update(c, active, status);
    }

    /** Aus Rust: Teilen-Menue ueber der sichtbaren Activity oeffnen. */
    public static boolean shareText(final String text) {
        final MainActivity a = current;
        if (a == null) return false;
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent send = new Intent(Intent.ACTION_SEND);
                send.setType("text/plain");
                send.putExtra(Intent.EXTRA_TEXT, text);
                a.startActivity(Intent.createChooser(send, "Link teilen"));
            }
        });
        return true;
    }
}
