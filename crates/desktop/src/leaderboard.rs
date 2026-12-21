use super::*;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

const API: &str = "https://dmabenchmark.vercel.app/api/leaderboard";
#[derive(Clone, Copy)]
struct Candidate {
    score: f64,
}
#[derive(Deserialize)]
struct Entry {
    name: String,
    score: f64,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Default)]
pub struct Board {
    pub open: bool,
    generation: u64,
    loading: bool,
    entries: Vec<Entry>,
    load_error: bool,
    best: f64,
    pending: Option<Candidate>,
    submitting: bool,
    feedback: Option<&'static str>,
}
impl Board {
    pub fn new(runtime: Option<&Runtime>) -> Self {
        Self {
            best: runtime.map_or(0.0, Runtime::submitted_score),
            ..Default::default()
        }
    }
    pub fn observe_full(&mut self, stats: &[Stats]) {
        let expected = [Mode::Speed, Mode::Throughput, Mode::Stress];
        if stats.len() != expected.len()
            || !stats.iter().zip(expected).all(|(result, mode)| {
                result.mode == mode
                    && result.finished
                    && result.failed == 0
                    && result.passed > 0
                    && !result.elapsed.is_zero()
            })
        {
            return;
        }
        let Some(score) = speed_average(&stats[0]).filter(|score| *score > 0.0) else {
            return;
        };
        self.offer(Candidate { score });
    }
    fn offer(&mut self, c: Candidate) {
        if !c.score.is_finite() || c.score <= self.best {
            return;
        }
        self.pending = Some(self.pending.map_or(c, |old| Candidate {
            score: old.score.max(c.score),
        }));
    }
}
fn client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}
fn fetch() -> Result<Vec<Entry>, reqwest::Error> {
    client()?
        .get(format!("{API}?type=default&limit=50&offset=0"))
        .send()?
        .error_for_status()?
        .json()
}
#[derive(Serialize)]
struct Submission<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    score: f64,
    name: &'a str,
    hwid: String,
}
fn submit(c: Candidate) -> Result<(), &'static str> {
    let url = std::env::var("DMA_LEADERBOARD_SUBMIT_URL")
        .ok()
        .or_else(|| option_env!("DMA_LEADERBOARD_SUBMIT_URL").map(str::to_owned))
        .and_then(|v| reqwest::Url::parse(&v).ok())
        .filter(|u| u.scheme() == "https")
        .ok_or("lb_gateway")?;
    // Use a domain-specific pseudonym. No host name, account name or raw machine GUID is sent.
    use sha2::{Digest, Sha256};
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut reg = std::process::Command::new(
        std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .ok_or("lb_device")?
            .join("System32/reg.exe"),
    );
    #[cfg(windows)]
    reg.creation_flags(0x08000000);
    let out = reg
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
            "/reg:64",
        ])
        .output()
        .map_err(|_| "lb_device")?;
    let output = String::from_utf8_lossy(&out.stdout);
    let guid = output
        .lines()
        .find_map(|l| l.split_once("REG_SZ").map(|(_, s)| s.trim()))
        .filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .ok_or("lb_device")?;
    let hwid = format!(
        "{:x}",
        Sha256::digest(format!("dma-leaderboard/v1/{}", guid.to_ascii_lowercase()))
    );
    let name = format!("DMA-{}", &hwid[..8]);
    let res = client()
        .map_err(|_| "lb_error")?
        .post(url)
        .json(&Submission {
            kind: "default",
            score: c.score,
            name: &name,
            hwid,
        })
        .send()
        .map_err(|_| "lb_error")?;
    match res.status().as_u16() {
        200 => {
            let record: Entry = res.json().map_err(|_| "lb_error")?;
            if record.kind == "default" && record.score == c.score {
                Ok(())
            } else {
                Err("lb_error")
            }
        }
        409 => Err("lb_conflict"),
        422 => Err("lb_invalid"),
        401 | 403 => Err("lb_gateway"),
        _ => Err("lb_error"),
    }
}
impl Dashboard {
    pub fn load_board(&mut self, cx: &mut Context<Self>) {
        self.board.open = true;
        self.settings = false;
        self.board.loading = true;
        self.board.entries.clear();
        self.board.load_error = false;
        self.board.generation += 1;
        let generation = self.board.generation;
        let task = cx.background_executor().spawn(async move { fetch() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                if this.board.generation != generation {
                    return;
                }
                this.board.loading = false;
                match result {
                    Ok(rows) => {
                        this.board.entries = rows
                            .into_iter()
                            .filter(|r| r.kind == "default" && r.score.is_finite() && r.score > 0.)
                            .collect()
                    }
                    Err(_) => this.board.load_error = true,
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify();
    }
    pub fn board_page(&self, cx: &Context<Self>) -> impl IntoElement {
        let l = self.preferences.locale;
        let mut list = div().flex().flex_col().gap_2().p_3();
        for (i, row) in self.board.entries.iter().enumerate() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(format!("#{}", i + 1))
                    .child(div().flex_1().truncate().child(row.name.clone()))
                    .child(format!("{:.0} pages/s", row.score)),
            )
        }
        let state = if self.board.loading {
            Some("lb_loading")
        } else if self.board.load_error {
            Some("lb_error")
        } else if self.board.entries.is_empty() {
            Some("lb_empty")
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("lb-back", l.text("back_dashboard")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.board.open = false;
                                this.page_revision += 1;
                                cx.notify()
                            },
                        )),
                    )
                    .child(div().flex_1().child(l.text("lb_title")))
                    .child(
                        Button::new("lb-refresh", l.text("lb_refresh"))
                            .disabled(self.board.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.load_board(cx))),
                    ),
            )
            .when_some(state, |page, key| page.child(l.text(key)))
            .child(
                ScrollArea::new("lb-rows")
                    .vertical()
                    .flex_1()
                    .min_h_0()
                    .child(list),
            )
    }
    fn confirm_score(&mut self, c: Candidate, cx: &mut Context<Self>) {
        if self.board.submitting {
            return;
        }
        self.board.submitting = true;
        self.board.feedback = None;
        let task = cx.background_executor().spawn(async move { submit(c) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.board.submitting = false;
                match result {
                    Ok(()) => {
                        this.board.best = c.score;
                        this.board.pending = None;
                        this.board.feedback =
                            Some(
                                if this.runtime.as_ref().is_some_and(|r| {
                                    r.save_submitted_score(this.board.best).is_ok()
                                }) {
                                    "lb_saved"
                                } else {
                                    "lb_cache"
                                },
                            );
                        if this.board.open {
                            this.load_board(cx)
                        }
                    }
                    Err(key) => this.board.feedback = Some(key),
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    pub fn board_footer(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let l = self.preferences.locale;
        let candidate = self.board.pending;
        if candidate.is_none() && self.board.feedback.is_none() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_1()
                .bg(cx.theme().colors.surface)
                .border_t_1()
                .border_color(cx.theme().colors.border)
                .when_some(self.board.feedback, |bar, key| bar.child(l.text(key)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when_some(candidate, |row, c| {
                            row.child(div().flex_1().child(l.format(
                                "lb_offer",
                                &[("score", format!("{:.0} pages/s", c.score))],
                            )))
                            .child(
                                Button::new("lb-submit", l.text("lb_submit"))
                                    .primary()
                                    .disabled(self.board.submitting)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.confirm_score(c, cx)
                                        }),
                                    ),
                            )
                        })
                        .child(
                            Button::new("lb-dismiss", l.text("lb_dismiss"))
                                .disabled(self.board.submitting)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.board.pending = None;
                                    this.board.feedback = None;
                                    cx.notify()
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn stats(mode: Mode, finished: bool, failed: u64, passed: u64) -> Stats {
        Stats {
            mode,
            planned_pages: passed,
            passed,
            failed,
            elapsed: Duration::from_secs(5),
            max_batch_time: Duration::from_millis(1),
            progress: 1.0,
            finished,
            speed_samples: Arc::from([100, 200]),
        }
    }

    #[test]
    fn only_a_successful_full_test_can_offer_a_default_score() {
        let mut board = Board::default();
        let full = [
            stats(Mode::Speed, true, 0, 500),
            stats(Mode::Throughput, true, 0, 1000),
            stats(Mode::Stress, true, 0, 1500),
        ];
        board.observe_full(&full);
        assert_eq!(board.pending.map(|candidate| candidate.score), Some(150.0));

        board.pending = None;
        let mut failed = full.clone();
        failed[1].failed = 1;
        board.observe_full(&failed);
        assert!(board.pending.is_none());

        board.observe_full(&full[..2]);
        assert!(board.pending.is_none());
        board.observe_full(&[stats(Mode::Speed, true, 0, 100)]);
        assert!(board.pending.is_none());
    }
}
