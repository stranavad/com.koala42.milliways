
fn drive(window: &mut gpui::Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let shots = std::env::var("SHOTS").unwrap();
            let keys = std::fs::read_to_string(std::env::var("STEPS").unwrap()).unwrap().leak();
            for line in keys.lines().filter(|l| !l.is_empty()) {
                let (what, arg) = line.split_once(' ').unwrap_or((line, ""));
                match what {
                    "wait" => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(arg.parse().unwrap()))
                            .await
                    }
                    "size" => {
                        let (w, h) = arg.split_once(' ').unwrap();
                        let size =
                            gpui::size(px(w.parse().unwrap()), px(h.parse().unwrap()));
                        let _ = cx.update(|window, _| window.resize(size));
                    }
                    "key" => {
                        let _ = cx.update(|window, cx| {
                            window.dispatch_keystroke(gpui::Keystroke::parse(arg).unwrap(), cx)
                        });
                    }
                    "type" => {
                        // Behind other windows nothing is drawn by itself, and only drawing tells
                        // a terminal its size.
                        let _ = cx.update(|window, cx| window.draw(cx).clear(cx));
                        cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                        for c in arg.chars() {
                            let _ = cx.update(|window, cx| {
                                let ks = gpui::Keystroke {
                                    key: if c == ' ' { "space".into() } else { c.to_string() },
                                    key_char: Some(c.to_string()),
                                    ..Default::default()
                                };
                                window.dispatch_keystroke(ks, cx)
                            });
                        }
                    }
                    "hover" | "click" | "double" | "drag" | "move" | "drop" => {
                        use gpui::PlatformInput::*;
                        let at: Vec<f32> =
                            arg.split(' ').map(|number| number.parse().unwrap()).collect();
                        let button = gpui::MouseButton::Left;
                        let point = |i: usize| gpui::point(px(at[i]), px(at[i + 1]));
                        let hover = |position, held: bool| {
                            MouseMove(gpui::MouseMoveEvent {
                                position,
                                pressed_button: held.then_some(button),
                                ..Default::default()
                            })
                        };
                        let down = |position, click_count| {
                            MouseDown(gpui::MouseDownEvent {
                                button,
                                position,
                                click_count,
                                ..Default::default()
                            })
                        };
                        let up = |position, click_count| {
                            MouseUp(gpui::MouseUpEvent {
                                button,
                                position,
                                click_count,
                                ..Default::default()
                            })
                        };
                        let start = point(0);
                        let events = match what {
                            "hover" => vec![hover(start, false)],
                            "click" => vec![hover(start, false), down(start, 1), up(start, 1)],
                            "double" => vec![
                                hover(start, false),
                                down(start, 1),
                                up(start, 1),
                                down(start, 2),
                                up(start, 2),
                            ],
                            // Stays held until `drop`.
                            "drag" => {
                                let end = point(2);
                                let middle = start + (end - start) * 0.5;
                                vec![
                                    hover(start, false),
                                    down(start, 1),
                                    hover(middle, true),
                                    hover(end, true),
                                    hover(end, true),
                                ]
                            }
                            "move" => vec![hover(start, true), hover(start, true)],
                            _ => vec![up(start, 1)],
                        };
                        for event in events {
                            let _ = cx.update(|window, cx| {
                                window.draw(cx).clear(cx);
                                window.dispatch_event(event, cx);
                            });
                        }
                    }
                    "shot" => {
                        cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                        let _ = cx.update(|window, cx| {
                            window.draw(cx).clear(cx);
                            match window.render_to_image() {
                                Ok(image) => image.save(format!("{shots}/{arg}.png")).unwrap(),
                                Err(e) => eprintln!("shot {arg}: {e:#}"),
                            }
                        });
                    }
                    _ => panic!("{line}"),
                }
            }
            let _ = cx.update(|_, cx| cx.quit());
        })
        .detach();
}
