package ai.openidea.android;

import android.hardware.input.InputManager;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;

/**
 * Tiny persistent Android input injection daemon launched via `app_process` over ADB.
 *
 * Reads single-line commands on stdin and injects them directly via InputManager's Binder proxy
 * with sub-millisecond latency (eliminating per-event `app_process` VM startup overhead and
 * enabling real-time 60Hz touch dragging and native mouse-wheel scrolling).
 *
 * Protocol (UTF-8, newline-delimited):
 *   d <x> <y>                 - Touch ACTION_DOWN
 *   m <x> <y>                 - Touch ACTION_MOVE
 *   u <x> <y>                 - Touch ACTION_UP
 *   c <x> <y>                 - Touch ACTION_CANCEL
 *   w <x> <y> <v> <h>         - Mouse ACTION_SCROLL (AXIS_VSCROLL / AXIS_HSCROLL)
 *   k <keycode>               - KeyEvent DOWN + UP
 *   t <text>                  - KeyCharacterMap text injection
 *   q                         - Exit cleanly
 */
public final class InputAgent {
    private static final int INJECT_INPUT_EVENT_MODE_ASYNC = 0;

    private final Object inputManager;
    private final Method injectMethod;

    private final MotionEvent.PointerProperties[] touchProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] touchCoords = new MotionEvent.PointerCoords[1];
    private final MotionEvent.PointerProperties[] mouseProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] mouseCoords = new MotionEvent.PointerCoords[1];

    private long touchDownTime = 0L;
    private KeyCharacterMap keyCharacterMap;

    private InputAgent(Object inputManager, Method injectMethod) {
        this.inputManager = inputManager;
        this.injectMethod = injectMethod;

        MotionEvent.PointerProperties tp = new MotionEvent.PointerProperties();
        tp.id = 0;
        tp.toolType = MotionEvent.TOOL_TYPE_FINGER;
        touchProps[0] = tp;
        touchCoords[0] = new MotionEvent.PointerCoords();

        MotionEvent.PointerProperties mp = new MotionEvent.PointerProperties();
        mp.id = 0;
        mp.toolType = MotionEvent.TOOL_TYPE_MOUSE;
        mouseProps[0] = mp;
        mouseCoords[0] = new MotionEvent.PointerCoords();
    }

    private static InputAgent create() throws Exception {
        // Android 14+ (API 34+) moved singleton injection to InputManagerGlobal.
        try {
            Class<?> globalCls = Class.forName("android.hardware.input.InputManagerGlobal");
            Object instance = globalCls.getMethod("getInstance").invoke(null);
            Method inject = globalCls.getMethod("injectInputEvent", InputEvent.class, int.class);
            if (instance != null) {
                return new InputAgent(instance, inject);
            }
        } catch (Throwable ignored) {
            // Fall through to Android 5-13 InputManager.
        }
        Method getInstance = InputManager.class.getMethod("getInstance");
        Object instance = getInstance.invoke(null);
        Method inject = InputManager.class.getMethod("injectInputEvent", InputEvent.class, int.class);
        if (instance == null) {
            throw new IllegalStateException("InputManager.getInstance() returned null");
        }
        return new InputAgent(instance, inject);
    }

    private void inject(InputEvent event) throws SecurityException {
        try {
            injectMethod.invoke(inputManager, event, INJECT_INPUT_EVENT_MODE_ASYNC);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof SecurityException) {
                throw (SecurityException) cause;
            }
        } catch (Throwable ignored) {
            // Ignore transient reflection failures on individual events.
        }
    }

    private void injectTouch(int action, float x, float y) {
        long now = SystemClock.uptimeMillis();
        if (action == MotionEvent.ACTION_DOWN) {
            touchDownTime = now;
        } else if (touchDownTime == 0L) {
            if (action == MotionEvent.ACTION_CANCEL) {
                return;
            }
            touchDownTime = now;
            if (action == MotionEvent.ACTION_MOVE) {
                action = MotionEvent.ACTION_DOWN;
            }
        }

        long downTime = touchDownTime;
        boolean ending = (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL);
        if (ending) {
            touchDownTime = 0L;
        }

        MotionEvent.PointerCoords c = touchCoords[0];
        c.clear();
        c.x = x;
        c.y = y;
        c.pressure = ending ? 0.0f : 1.0f;
        c.size = 1.0f;

        MotionEvent ev = MotionEvent.obtain(
                downTime,
                now,
                action,
                1,
                touchProps,
                touchCoords,
                0,
                0,
                1.0f,
                1.0f,
                0,
                0,
                InputDevice.SOURCE_TOUCHSCREEN,
                0);
        try {
            inject(ev);
        } finally {
            ev.recycle();
        }
    }

    private void injectScroll(float x, float y, float vscroll, float hscroll) {
        long now = SystemClock.uptimeMillis();
        MotionEvent.PointerCoords c = mouseCoords[0];
        c.clear();
        c.x = x;
        c.y = y;
        c.setAxisValue(MotionEvent.AXIS_VSCROLL, vscroll);
        c.setAxisValue(MotionEvent.AXIS_HSCROLL, hscroll);

        MotionEvent ev = MotionEvent.obtain(
                now,
                now,
                MotionEvent.ACTION_SCROLL,
                1,
                mouseProps,
                mouseCoords,
                0,
                0,
                1.0f,
                1.0f,
                0,
                0,
                InputDevice.SOURCE_MOUSE,
                0);
        try {
            inject(ev);
        } finally {
            ev.recycle();
        }
    }

    private void injectKey(int keycode) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(
                now, now, KeyEvent.ACTION_DOWN, keycode, 0, 0,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent up = new KeyEvent(
                now, now, KeyEvent.ACTION_UP, keycode, 0, 0,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        inject(down);
        inject(up);
    }

    private void injectText(String text) {
        if (text.isEmpty()) {
            return;
        }
        if (keyCharacterMap == null) {
            keyCharacterMap = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
        }
        KeyEvent[] events = keyCharacterMap.getEvents(text.toCharArray());
        if (events == null) {
            return;
        }
        for (KeyEvent ev : events) {
            inject(ev);
        }
    }

    private boolean handleLine(String line) {
        if (line.isEmpty()) {
            return true;
        }
        char cmd = line.charAt(0);
        if (cmd == 'q') {
            return false;
        }
        if (cmd == 't') {
            if (line.length() > 2 && line.charAt(1) == ' ') {
                injectText(line.substring(2));
            }
            return true;
        }
        String[] parts = line.split(" ");
        try {
            switch (cmd) {
                case 'd':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_DOWN, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'm':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_MOVE, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'u':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_UP, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'c':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_CANCEL, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'w':
                    if (parts.length >= 5) {
                        injectScroll(
                                Float.parseFloat(parts[1]),
                                Float.parseFloat(parts[2]),
                                Float.parseFloat(parts[3]),
                                Float.parseFloat(parts[4]));
                    }
                    break;
                case 'k':
                    if (parts.length >= 2) {
                        injectKey(Integer.parseInt(parts[1]));
                    }
                    break;
                default:
                    break;
            }
        } catch (NumberFormatException ignored) {
            // Ignore malformed numeric arguments.
        }
        return true;
    }

    public static void main(String[] args) {
        InputAgent agent;
        try {
            agent = create();
        } catch (Throwable t) {
            System.out.println("ERR:INIT:" + t.getClass().getSimpleName());
            System.out.flush();
            System.exit(1);
            return;
        }

        System.out.println("READY");
        System.out.flush();

        try (BufferedReader reader = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8))) {
            String line;
            while ((line = reader.readLine()) != null) {
                if (!agent.handleLine(line)) {
                    break;
                }
            }
        } catch (SecurityException se) {
            System.out.println("ERR:SECURITY");
            System.out.flush();
            System.exit(2);
        } catch (Throwable ignored) {
            // Exit cleanly on broken stdin pipe.
        }
    }
}
