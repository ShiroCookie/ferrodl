package dev.ferrodl.app;

import android.app.NativeActivity;
import android.content.Intent;
import android.os.Bundle;

/**
 * Duenne Huelle um NativeActivity (die App selbst ist Rust):
 * nimmt per "Teilen" gesendete Links an und oeffnet das Teilen-Menue.
 */
public class MainActivity extends NativeActivity {
    private static String pending;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (savedInstanceState == null) {
            grab(getIntent());
        }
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

    /** Wird aus Rust aufgerufen. */
    public void shareText(final String text) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent send = new Intent(Intent.ACTION_SEND);
                send.setType("text/plain");
                send.putExtra(Intent.EXTRA_TEXT, text);
                startActivity(Intent.createChooser(send, "Link teilen"));
            }
        });
    }
}
