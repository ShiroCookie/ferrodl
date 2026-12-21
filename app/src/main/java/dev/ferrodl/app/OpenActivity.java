package dev.ferrodl.app;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.os.Bundle;
import android.widget.Toast;
import java.io.File;

/**
 * Unsichtbarer Zwischenschritt fuer "Download fertig": Antippen oeffnet die Datei, auch wenn
 * FerroDL inzwischen beendet wurde (die Freigabe im FileProvider gilt nur im laufenden Prozess).
 * Nicht exportiert: nur die eigene Benachrichtigung kann das ausloesen.
 */
public class OpenActivity extends Activity {
    static final String PATH = "path";

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String path = getIntent().getStringExtra(PATH);
        File f = path == null ? null : new File(path);
        String error = null;
        if (f == null || !f.isFile()) {
            error = "Datei nicht mehr vorhanden";
        } else {
            Intent v = MainActivity.viewIntent(this, f);
            try {
                if (v == null) {
                    error = "Datei kann nicht geöffnet werden";
                } else {
                    startActivity(v);
                }
            } catch (ActivityNotFoundException e) {
                error = "Keine App zum Öffnen gefunden (" + v.getType() + ")";
            }
        }
        if (error != null) Toast.makeText(getApplicationContext(), error, Toast.LENGTH_LONG).show();
        finish();
    }
}
