package dev.ferrodl.app;

import com.google.zxing.BinaryBitmap;
import com.google.zxing.DecodeHintType;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.ReaderException;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;
import java.util.Collections;
import java.util.Map;
import java.util.regex.Pattern;

/** Liest QR-Codes aus einem Graustufenbild; ohne Android-Klassen, damit es am PC testbar ist. */
final class QrDecoder {
    private static final Map<DecodeHintType, ?> HINTS = Collections.singletonMap(DecodeHintType.TRY_HARDER, Boolean.TRUE);
    private static final Pattern PAIRING = Pattern.compile("https?://\\S+#key=\\S+", Pattern.CASE_INSENSITIVE);

    private QrDecoder() {}

    /** luma: Zeile fuer Zeile, 1 Byte je Bildpunkt (Anfang eines NV21-Kamerabilds). null = kein Code */
    static String decode(byte[] luma, int width, int height) {
        try {
            PlanarYUVLuminanceSource src = new PlanarYUVLuminanceSource(luma, width, height, 0, 0, width, height, false);
            return new QRCodeReader().decode(new BinaryBitmap(new HybridBinarizer(src)), HINTS).getText();
        } catch (ReaderException | RuntimeException e) {
            return null; // auf diesem Bild nichts Lesbares
        }
    }

    /** Kopplungslink des Hyperbolic-Sync-Servers: Adresse/#key=Schluessel */
    static boolean isPairing(String text) {
        return PAIRING.matcher(text.trim()).matches();
    }
}
