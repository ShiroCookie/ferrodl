package dev.ferrodl.app;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.SurfaceTexture;
import android.hardware.Camera;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.TextView;
import android.widget.Toast;
import java.util.List;

/**
 * QR-Code zum Koppeln mit dem Sync-Server einlesen. Die Bilder werden nur auf dem Geraet
 * ausgewertet und nie gespeichert. Der gelesene Link enthaelt den Zugangsschluessel und darf
 * deshalb nicht ins Protokoll.
 *
 * Camera1 ist zwar veraltet, funktioniert aber auf allen Geraeten und braucht hier viel weniger Code.
 */
@SuppressWarnings("deprecation")
public class ScanActivity extends Activity implements TextureView.SurfaceTextureListener {
    private static final String HINT = "QR-Code von Hyperbolic oder der Server-Webseite ins Bild halten";

    private TextureView view;
    private TextView hint;
    private HandlerThread thread;
    private Handler handler;
    /** nur im Kamera-Thread benutzt */
    private Camera camera;
    private volatile boolean done;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        view = new TextureView(this);
        view.setSurfaceTextureListener(this);
        root.addView(view);
        int pad = Math.round(16 * getResources().getDisplayMetrics().density);
        hint = new TextView(this);
        hint.setText(HINT);
        hint.setTextColor(Color.WHITE);
        hint.setTextSize(16);
        hint.setGravity(Gravity.CENTER);
        hint.setPadding(pad, pad, pad, pad);
        hint.setBackgroundColor(0xB0000000);
        root.addView(hint, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM));
        root.setFitsSystemWindows(true);
        setContentView(root);
        if (!allowed() && state == null) requestPermissions(new String[] {Manifest.permission.CAMERA}, 1);
    }

    private boolean allowed() {
        return checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        // leer = Abfrage abgebrochen; erlaubt: onResume startet die Kamera
        if (results.length > 0 && !allowed()) {
            fail("Ohne Kamera-Berechtigung geht es nur mit dem Kopplungslink");
        }
    }

    private void fail(String message) {
        Toast.makeText(getApplicationContext(), message, Toast.LENGTH_LONG).show();
        finish();
    }

    @Override
    protected void onResume() {
        super.onResume();
        start();
    }

    @Override
    protected void onPause() {
        stop();
        super.onPause();
    }

    private void start() {
        if (thread != null || done || !allowed() || !view.isAvailable()) return;
        thread = new HandlerThread("Kamera");
        thread.start();
        handler = new Handler(thread.getLooper());
        final SurfaceTexture surface = view.getSurfaceTexture();
        final int rotation = getWindowManager().getDefaultDisplay().getRotation();
        handler.post(new Runnable() {
            @Override
            public void run() {
                open(surface, rotation);
            }
        });
    }

    private void stop() {
        if (thread == null) return;
        handler.post(new Runnable() {
            @Override
            public void run() {
                if (camera == null) return;
                camera.setPreviewCallbackWithBuffer(null);
                camera.release();
                camera = null;
            }
        });
        thread.quitSafely();
        try {
            // die Bildflaeche darf erst danach verschwinden
            thread.join(2000);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        thread = null;
        handler = null;
    }

    private void open(SurfaceTexture surface, int rotation) {
        try {
            int id = cameraId();
            camera = Camera.open(id);
            Camera.Parameters p = camera.getParameters();
            final Camera.Size size = pickSize(p.getSupportedPreviewSizes());
            p.setPreviewSize(size.width, size.height);
            p.setPreviewFormat(ImageFormat.NV21);
            List<String> focus = p.getSupportedFocusModes();
            if (focus != null && focus.contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE)) {
                p.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE);
            } else if (focus != null && focus.contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_VIDEO)) {
                p.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_VIDEO);
            }
            camera.setParameters(p);
            Camera.CameraInfo info = new Camera.CameraInfo();
            Camera.getCameraInfo(id, info);
            int screen = rotation == Surface.ROTATION_90 ? 90 : rotation == Surface.ROTATION_180 ? 180
                    : rotation == Surface.ROTATION_270 ? 270 : 0;
            final int turn = info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT
                    ? (360 - (info.orientation + screen) % 360) % 360
                    : (info.orientation - screen + 360) % 360;
            camera.setDisplayOrientation(turn);
            camera.setPreviewTexture(surface);
            camera.addCallbackBuffer(new byte[size.width * size.height * 3 / 2]);
            camera.setPreviewCallbackWithBuffer(new Camera.PreviewCallback() {
                @Override
                public void onPreviewFrame(byte[] data, Camera c) {
                    if (done || data == null) return;
                    found(QrDecoder.decode(data, size.width, size.height));
                    // erst jetzt das naechste Bild: so staut sich nichts
                    if (!done) c.addCallbackBuffer(data);
                }
            });
            camera.startPreview();
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    boolean upright = turn % 180 != 0;
                    crop(upright ? size.height : size.width, upright ? size.width : size.height);
                }
            });
        } catch (Exception e) {
            android.util.Log.w("FerroDL", "Kamera: " + e);
            if (camera != null) {
                camera.release();
                camera = null;
            }
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    fail("Kamera nicht verfügbar");
                }
            });
        }
    }

    /** Rueckkamera, sonst die erste */
    private static int cameraId() {
        Camera.CameraInfo info = new Camera.CameraInfo();
        for (int i = 0; i < Camera.getNumberOfCameras(); i++) {
            Camera.getCameraInfo(i, info);
            if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) return i;
        }
        return 0;
    }

    /** Moeglichst nah an 1280x720: scharf genug fuer lange Links und schnell auszuwerten */
    private static Camera.Size pickSize(List<Camera.Size> sizes) {
        Camera.Size best = sizes.get(0);
        for (Camera.Size s : sizes) {
            if (Math.abs(s.width * s.height - 1280 * 720) < Math.abs(best.width * best.height - 1280 * 720)) best = s;
        }
        return best;
    }

    /** Bild fuellt die Flaeche ohne Verzerrung (Ueberstand wird abgeschnitten) */
    private void crop(int width, int height) {
        float vw = view.getWidth(), vh = view.getHeight();
        if (vw == 0 || vh == 0) return;
        float scale = Math.max(vw / width, vh / height);
        Matrix m = new Matrix();
        m.setScale(width * scale / vw, height * scale / vh, vw / 2, vh / 2);
        view.setTransform(m);
    }

    private void found(final String text) {
        if (text == null) return;
        if (QrDecoder.isPairing(text)) {
            done = true;
            MainActivity.scanned(text.trim());
        }
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (done) {
                    finish();
                } else {
                    hint.setText("Das ist kein Kopplungscode. " + HINT);
                }
            }
        });
    }

    @Override
    public void onSurfaceTextureAvailable(SurfaceTexture s, int w, int h) {
        start();
    }

    @Override
    public void onSurfaceTextureSizeChanged(SurfaceTexture s, int w, int h) {}

    @Override
    public boolean onSurfaceTextureDestroyed(SurfaceTexture s) {
        stop();
        return true;
    }

    @Override
    public void onSurfaceTextureUpdated(SurfaceTexture s) {}
}
