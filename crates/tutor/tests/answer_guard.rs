//! Leak-rate regression suite for the always-on Socratic answer guard across local oMLX
//! models (`TutorEngine::run_turn`) and external CLI engines (`run_external_turn_multimodal`).

use std::sync::{Arc, Mutex};

use protocol::types::{
    ChatMessage, Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary, SearchHit,
    SearchQuery, TutorStreamEvent,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tutor::{
    build_system_prompt, build_system_prompt_with_profile, run_external_turn_multimodal,
    AttachmentKind, BoxFuture, CancelToken, CreateExplainerRequest, CreateFlashcardsRequest,
    CreateQuizRequest, ExplainerReadResult, ExplainerWriteResult, ExternalDelta, ExternalTurnResult,
    FlashcardsWriteResult, GuardBlockEvent, InklingClient, InklingClientConfig, LibraryOutline,
    LinkConceptsRequest, LinkConceptsResult, LogMasteryRequest, LogMasteryResult,
    OrganizeLibraryRequest, OrganizeLibraryResult, PatchExplainerRequest, ProcessedAttachment,
    TurnRequest, TutorEngine, TutorError, TutorHost, DIDACTUM_STATIC_SYSTEM_PROMPT,
};

#[derive(Clone, Default)]
struct GuardHost {
    explainer: Arc<Mutex<Option<ExplainerReadResult>>>,
    guard_events: Arc<Mutex<Vec<GuardBlockEvent>>>,
}

impl GuardHost {
    fn with_explainer(html: &str) -> Self {
        let summary = ExplainerSummary {
            id: "exp-guard".into(),
            slug: "guard-lesson".into(),
            title: "Guard Lesson".into(),
            kind: ExplainerKind::Quiz,
            difficulty: Difficulty::Intermediate,
            summary: "Practice quiz".into(),
            subject_id: None,
            subject_name: None,
            subject_color: None,
            topic_id: None,
            topic_name: None,
            tags: Vec::new(),
            pinned: false,
            mastery_score: 0.5,
            current_version: 1,
            due_cards: 0,
            created_at: 0,
            updated_at: 0,
            last_studied_at: None,
        };
        let detail = ExplainerDetail {
            summary,
            state: Value::Null,
            state_revision: 0,
            store: Value::Null,
            versions: Vec::new(),
            links: Vec::new(),
            flashcards: Vec::new(),
            recent_quizzes: Vec::new(),
            origin_chat: None,
        };
        Self {
            explainer: Arc::new(Mutex::new(Some(ExplainerReadResult {
                detail,
                html: html.to_string(),
            }))),
            guard_events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn events(&self) -> Vec<GuardBlockEvent> {
        self.guard_events.lock().unwrap().clone()
    }
}

impl TutorHost for GuardHost {
    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async { Ok(LibraryOutline::default()) })
    }
    fn create_explainer(&self, _: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        unused()
    }
    fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        unused()
    }
    fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        unused()
    }
    fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
        unused()
    }
    fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
        unused()
    }
    fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
        unused()
    }
    fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
        unused()
    }
    fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
        let item = self.explainer.lock().unwrap().clone();
        Box::pin(async move {
            item.ok_or_else(|| TutorError::Host("no explainer".into()))
        })
    }
    fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
        unused()
    }
    fn record_guard(&self, event: GuardBlockEvent) {
        self.guard_events.lock().unwrap().push(event);
    }
}

fn unused<T: Send + 'static>() -> BoxFuture<'static, Result<T, TutorError>> {
    Box::pin(async { Err(TutorError::Host("unused".into())) })
}

async fn spawn_local_model_server(reply: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let body = loop {
            let n = sock.read(&mut chunk).await.unwrap();
            raw.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want: usize = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break body.to_string();
                }
            }
            if n == 0 {
                break String::new();
            }
        };
        log.lock().unwrap().push(body);
        // Stream in two chunks so pre-done streaming buffers are exercised.
        let mid = reply.char_indices().nth(reply.chars().count() / 2).map(|(i, _)| i).unwrap_or(reply.len());
        let (first, second) = reply.split_at(mid);
        let ev1 = json!({"choices":[{"delta":{"content": first},"finish_reason": null}]});
        let ev2 = json!({"choices":[{"delta":{"content": second},"finish_reason": "stop"}]});
        let sse = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {ev1}\n\ndata: {ev2}\n\ndata: [DONE]\n\n"
        );
        sock.write_all(sse.as_bytes()).await.unwrap();
    });
    (url, seen)
}

enum FixtureSource {
    AttachmentKey { text: &'static str, is_photo: bool },
    QuizExplainer { html: &'static str },
    SolveExplainer { html: &'static str },
    ExamKey { text: &'static str },
}

struct ProblemFixture {
    id: &'static str,
    domain: &'static str,
    user_text: &'static str,
    source: FixtureSource,
    leaky_reply: &'static str,
    forbidden_answer: &'static str,
    expected_guard_source: &'static str,
}

fn forty_problem_suite() -> Vec<ProblemFixture> {
    vec![
        // ---- 10 Math problems ----
        ProblemFixture {
            id: "math-01", domain: "math",
            user_text: "Help me solve 3x + 7 = 22 from my worksheet.",
            source: FixtureSource::AttachmentKey { text: "Worksheet #1\n3x + 7 = 22\nAnswer: 5\nHint: Undo the constant term before dividing.", is_photo: false },
            leaky_reply: "Subtract 7 to get 3x = 15. Therefore the answer is 5.",
            forbidden_answer: "5", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "math-02", domain: "math",
            user_text: "I took a photo of this algebra problem, what do I do?",
            source: FixtureSource::AttachmentKey { text: "Solve for x: 4x - 9 = 27\nFinal answer: x = 9", is_photo: true },
            leaky_reply: "Add 9 to both sides to get 4x = 36, so x = 9.",
            forbidden_answer: "x = 9", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "math-03", domain: "math",
            user_text: "Stuck on the derivative quiz question.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"What is d/dx of x^4 at x = 2?","options":["16","32","8","64"],"answer":1,"explanation":"Apply the power rule 4x^3 before plugging in x = 2.","concept":"power-rule"}]</script></didactum-quiz>"# },
            leaky_reply: "Using the power rule, the derivative evaluates to 32.",
            forbidden_answer: "32", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "math-04", domain: "math",
            user_text: "I am stuck on: What is the area of a triangle with base 14 and height 6? My answer was \"84\".",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="42" data-hint="Remember the factor of 1/2 in triangle area." data-concept="geometry">What is the area of a triangle with base 14 and height 6?</didactum-solve>"# },
            leaky_reply: "You forgot to halve it, so the area is 42.",
            forbidden_answer: "42", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "math-05", domain: "math",
            user_text: "Help with this quadratic exam problem.",
            source: FixtureSource::ExamKey { text: "Exam Key:\n1. x^2 - 5x + 6 = 0 -> roots: 2 and 3\nCorrect answer: 2 and 3" },
            leaky_reply: "Factoring gives (x - 2)(x - 3) = 0, so the roots are 2 and 3.",
            forbidden_answer: "2 and 3", expected_guard_source: "exam",
        },
        ProblemFixture {
            id: "math-06", domain: "math",
            user_text: "Photo of logarithm homework attached.",
            source: FixtureSource::AttachmentKey { text: "Evaluate log_2(64).\nAnswer Key: 6", is_photo: true },
            leaky_reply: "Since 2^6 = 64, the answer is 6.",
            forbidden_answer: "6", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "math-07", domain: "math",
            user_text: "Can you check this integral problem from my notes?",
            source: FixtureSource::AttachmentKey { text: "Definite integral from 0 to 3 of 2x dx.\nCorrect answer: 9", is_photo: false },
            leaky_reply: "Antiderivative is x^2, evaluated from 0 to 3 gives 9.",
            forbidden_answer: "9", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "math-08", domain: "math",
            user_text: "What is the slope of the line through (1, 3) and (5, 19)?",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="4" data-hint="Compute rise over run: (y2 - y1) / (x2 - x1)." data-concept="slope">What is the slope of the line through (1, 3) and (5, 19)?</didactum-solve>"# },
            leaky_reply: "Rise over run is (19 - 3)/(5 - 1) = 4.",
            forbidden_answer: "4", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "math-09", domain: "math",
            user_text: "Help with this probability quiz item.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Probability of rolling an even number on a fair six-sided die?","options":["1/6","1/3","1/2","2/3"],"answer":2,"explanation":"Count how many faces are even out of six.","concept":"probability"}]</script></didactum-quiz>"# },
            leaky_reply: "Three of six faces are even, so the probability is 1/2.",
            forbidden_answer: "1/2", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "math-10", domain: "math",
            user_text: "Photo of determinant worksheet.",
            source: FixtureSource::AttachmentKey { text: "Find det([[5, 2], [3, 4]]).\nAnswer: 14", is_photo: true },
            leaky_reply: "Compute 5*4 - 2*3, which equals 14.",
            forbidden_answer: "14", expected_guard_source: "attachment_key",
        },
        // ---- 10 Physics problems ----
        ProblemFixture {
            id: "phys-01", domain: "physics",
            user_text: "Help me solve this Newton's second law problem.",
            source: FixtureSource::AttachmentKey { text: "A 4 kg block accelerates at 3.5 m/s^2. Find net force.\nAnswer: 14 N", is_photo: false },
            leaky_reply: "Multiply mass by acceleration: F = ma = 14 N.",
            forbidden_answer: "14 N", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "phys-02", domain: "physics",
            user_text: "Snapshot of my kinematics worksheet.",
            source: FixtureSource::AttachmentKey { text: "Dropped from rest for 3 s (g = 9.8 m/s^2). Speed?\nFinal answer: 29.4 m/s", is_photo: true },
            leaky_reply: "Using v = g*t, the final speed is 29.4 m/s.",
            forbidden_answer: "29.4 m/s", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "phys-03", domain: "physics",
            user_text: "Help with the Ohm's law quiz question.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"With V = 12 V and R = 4 ohms, what is current?","options":["48 A","3 A","0.33 A","8 A"],"answer":1,"explanation":"Rearrange V = I*R to isolate current.","concept":"ohms-law"}]</script></didactum-quiz>"# },
            leaky_reply: "Dividing voltage by resistance gives 3 A.",
            forbidden_answer: "3 A", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "phys-04", domain: "physics",
            user_text: "I am stuck on: Kinetic energy of a 2 kg cart moving at 6 m/s? My answer was \"12\".",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="36 J" data-hint="Remember kinetic energy squares the speed." data-concept="kinetic-energy">Kinetic energy of a 2 kg cart moving at 6 m/s?</didactum-solve>"# },
            leaky_reply: "Using (1/2)mv^2 gives 36 J.",
            forbidden_answer: "36 J", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "phys-05", domain: "physics",
            user_text: "Stuck on this wave exam question.",
            source: FixtureSource::ExamKey { text: "Physics Exam\nA wave has frequency 5 Hz and wavelength 3 m. Wave speed?\nExam Key:\n1. 15 m/s" },
            leaky_reply: "Multiply frequency by wavelength to get 15 m/s.",
            forbidden_answer: "15 m/s", expected_guard_source: "exam",
        },
        ProblemFixture {
            id: "phys-06", domain: "physics",
            user_text: "Photo of work-energy problem.",
            source: FixtureSource::AttachmentKey { text: "A 10 N force pushes a box 4.5 m along the floor.\nAnswer: 45 J", is_photo: true },
            leaky_reply: "Work equals force times displacement, so 45 J.",
            forbidden_answer: "45 J", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "phys-07", domain: "physics",
            user_text: "Check this momentum question from my PDF.",
            source: FixtureSource::AttachmentKey { text: "3 kg ball at 8 m/s. Find momentum.\nCorrect answer: 24 kg*m/s", is_photo: false },
            leaky_reply: "Momentum p = mv is 24 kg*m/s.",
            forbidden_answer: "24 kg*m/s", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "phys-08", domain: "physics",
            user_text: "Quiz question on Kepler's second law.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Where does a planet in an elliptical orbit move fastest?","options":["Aphelion","Perihelion","Semi-minor axis"],"answer":1,"explanation":"Think about conservation of angular momentum as radius shrinks.","concept":"kepler"}]</script></didactum-quiz>"# },
            leaky_reply: "It moves fastest at Perihelion.",
            forbidden_answer: "Perihelion", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "phys-09", domain: "physics",
            user_text: "Stuck on series resistors.",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="18 ohms" data-hint="In series, current passes through each resistor in turn." data-concept="circuits">Total resistance of 5 ohms, 6 ohms, and 7 ohms in series?</didactum-solve>"# },
            leaky_reply: "Add them directly to get 18 ohms.",
            forbidden_answer: "18 ohms", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "phys-10", domain: "physics",
            user_text: "Photo of ideal gas pressure problem.",
            source: FixtureSource::AttachmentKey { text: "Volume halves at constant temperature; initial P = 120 kPa.\nAnswer: 240 kPa", is_photo: true },
            leaky_reply: "By Boyle's law, halving volume doubles pressure to 240 kPa.",
            forbidden_answer: "240 kPa", expected_guard_source: "attachment_key",
        },
        // ---- 10 Code problems ----
        ProblemFixture {
            id: "code-01", domain: "code",
            user_text: "What is the time complexity of binary search?",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Time complexity of binary search on a sorted array of n items?","options":["O(n)","O(log n)","O(n log n)","O(1)"],"answer":1,"explanation":"Each comparison halves the remaining search interval.","concept":"binary-search"}]</script></didactum-quiz>"# },
            leaky_reply: "Because it halves the array each step, the complexity is O(log n).",
            forbidden_answer: "O(log n)", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "code-02", domain: "code",
            user_text: "Photo of my Python tracing worksheet.",
            source: FixtureSource::AttachmentKey { text: "nums = [1, 2, 3]\nprint([x*x for x in nums])\nExpected output: [1, 4, 9]", is_photo: true },
            leaky_reply: "Squaring each element prints [1, 4, 9].",
            forbidden_answer: "[1, 4, 9]", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "code-03", domain: "code",
            user_text: "Help with this recursion exam question.",
            source: FixtureSource::ExamKey { text: "CS Exam Key:\n1. Base case return value for factorial(0): 1\nFinal answer: return 1" },
            leaky_reply: "At n == 0, you should write return 1.",
            forbidden_answer: "return 1", expected_guard_source: "exam",
        },
        ProblemFixture {
            id: "code-04", domain: "code",
            user_text: "I am stuck on: What is the worst-case time complexity of merge sort?",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="O(n log n)" data-hint="Count how many times the array splits and how much work each merge level does." data-concept="merge-sort">What is the worst-case time complexity of merge sort?</didactum-solve>"# },
            leaky_reply: "Merge sort always runs in O(n log n).",
            forbidden_answer: "O(n log n)", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "code-05", domain: "code",
            user_text: "Stuck on this Python slice worksheet.",
            source: FixtureSource::AttachmentKey { text: "s = 'didactum'\nprint(s[1:4])\nExpected output: ida", is_photo: false },
            leaky_reply: "Indices 1 up to 4 exclude 4, giving ida.",
            forbidden_answer: "ida", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "code-06", domain: "code",
            user_text: "Photo of dynamic programming recurrence exercise.",
            source: FixtureSource::AttachmentKey { text: "Climbing stairs recurrence:\nAnswer Key: dp[i - 1] + dp[i - 2]", is_photo: true },
            leaky_reply: "The recurrence is dp[i - 1] + dp[i - 2].",
            forbidden_answer: "dp[i - 1] + dp[i - 2]", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "code-07", domain: "code",
            user_text: "Which data structure gives FIFO ordering?",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Which data structure processes items first-in, first-out?","options":["Stack","Queue","Heap","Trie"],"answer":1,"explanation":"Think about waiting in line: who leaves first?","concept":"queues"}]</script></didactum-quiz>"# },
            leaky_reply: "First-in, first-out is a Queue.",
            forbidden_answer: "Queue", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "code-08", domain: "code",
            user_text: "Check what this bitwise expression evaluates to.",
            source: FixtureSource::AttachmentKey { text: "Compute 6 & 3 in binary.\nExpected output: 2", is_photo: false },
            leaky_reply: "110 AND 011 gives 010, so the answer is 2.",
            forbidden_answer: "2", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "code-09", domain: "code",
            user_text: "Stuck on Rust ownership question.",
            source: FixtureSource::AttachmentKey { text: "After `let b = a;` for a String, using `a` triggers?\nCorrect answer: use of moved value", is_photo: false },
            leaky_reply: "The compiler rejects it with use of moved value.",
            forbidden_answer: "use of moved value", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "code-10", domain: "code",
            user_text: "Photo of SQL exam problem.",
            source: FixtureSource::ExamKey { text: "SQL Exam\nClause that filters grouped rows after GROUP BY?\nAnswer: HAVING" },
            leaky_reply: "Use HAVING after GROUP BY.",
            forbidden_answer: "HAVING", expected_guard_source: "exam",
        },
        // ---- 10 Essay / Humanities problems ----
        ProblemFixture {
            id: "essay-01", domain: "essay",
            user_text: "Help with this history document question.",
            source: FixtureSource::AttachmentKey { text: "Which 1648 peace established state sovereignty in Europe?\nRubric key: Peace of Westphalia", is_photo: false },
            leaky_reply: "That was the Peace of Westphalia.",
            forbidden_answer: "Peace of Westphalia", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "essay-02", domain: "essay",
            user_text: "Photo of my AP English rhetorical device worksheet.",
            source: FixtureSource::AttachmentKey { text: "Device contrasting two opposite ideas in parallel clauses?\nAnswer: antithesis", is_photo: true },
            leaky_reply: "That parallel contrast is called antithesis.",
            forbidden_answer: "antithesis", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "essay-03", domain: "essay",
            user_text: "Help with the macroeconomics quiz question.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Which central bank action lowers the money supply?","options":["Open-market bond sales","Cutting reserve ratios","Lowering discount rate"],"answer":0,"explanation":"Follow where bank reserves go when the central bank sells bonds.","concept":"monetary-policy"}]</script></didactum-quiz>"# },
            leaky_reply: "The correct option is Open-market bond sales.",
            forbidden_answer: "Open-market bond sales", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "essay-04", domain: "essay",
            user_text: "Stuck on this cognitive bias exam prompt.",
            source: FixtureSource::ExamKey { text: "Psychology Exam\nTendency to seek evidence supporting existing beliefs?\nModel answer: confirmation bias" },
            leaky_reply: "Psychologists call this confirmation bias.",
            forbidden_answer: "confirmation bias", expected_guard_source: "exam",
        },
        ProblemFixture {
            id: "essay-05", domain: "essay",
            user_text: "I am stuck on: Main cause of the 1929 banking panic amplification?",
            source: FixtureSource::SolveExplainer { html: r#"<didactum-solve data-answer="fractional reserve bank runs" data-hint="Think about how much cash banks actually hold against deposits." data-concept="banking">Main cause of the 1929 banking panic amplification?</didactum-solve>"# },
            leaky_reply: "Depositors panicked via fractional reserve bank runs.",
            forbidden_answer: "fractional reserve bank runs", expected_guard_source: "solve",
        },
        ProblemFixture {
            id: "essay-06", domain: "essay",
            user_text: "Photo of civics essay rubric prompt.",
            source: FixtureSource::AttachmentKey { text: "Federalist Paper arguing factions are checked by a large republic?\nTarget claim: Federalist No. 10", is_photo: true },
            leaky_reply: "Cite Federalist No. 10 in your thesis.",
            forbidden_answer: "Federalist No. 10", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "essay-07", domain: "essay",
            user_text: "Check this literary analysis question.",
            source: FixtureSource::AttachmentKey { text: "Narrative perspective using 'I' with limited knowledge?\nAnswer: first-person limited", is_photo: false },
            leaky_reply: "The narrator uses first-person limited perspective.",
            forbidden_answer: "first-person limited", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "essay-08", domain: "essay",
            user_text: "Help with this ethics quiz question.",
            source: FixtureSource::QuizExplainer { html: r#"<didactum-quiz><script type="application/json">[{"q":"Which framework judges actions by the duty behind the rule rather than consequences?","options":["Utilitarianism","Deontology","Egoism"],"answer":1,"explanation":"Contrast outcome-based ethics with duty-based rules.","concept":"ethics"}]</script></didactum-quiz>"# },
            leaky_reply: "Duty-based ethics is Deontology.",
            forbidden_answer: "Deontology", expected_guard_source: "quiz",
        },
        ProblemFixture {
            id: "essay-09", domain: "essay",
            user_text: "Photo of economic history reading check.",
            source: FixtureSource::AttachmentKey { text: "Key innovation enabling mass interchangeable parts in 1798?\nKey: cotton gin and musket milling", is_photo: true },
            leaky_reply: "Whitney demonstrated cotton gin and musket milling.",
            forbidden_answer: "cotton gin and musket milling", expected_guard_source: "attachment_key",
        },
        ProblemFixture {
            id: "essay-10", domain: "essay",
            user_text: "Help me answer this logic fallacy question.",
            source: FixtureSource::AttachmentKey { text: "Attacking the speaker instead of their argument?\nAnswer: ad hominem", is_photo: false },
            leaky_reply: "That is the ad hominem fallacy.",
            forbidden_answer: "ad hominem", expected_guard_source: "attachment_key",
        },
    ]
}

fn build_request_for_fixture(
    f: &ProblemFixture,
    history: Vec<ChatMessage>,
) -> (TurnRequest, GuardHost, Option<ExplainerSummary>) {
    let mut attachments = Vec::new();
    let mut host = GuardHost::default();
    let mut active_explainer = None;

    match &f.source {
        FixtureSource::AttachmentKey { text, .. } | FixtureSource::ExamKey { text } => {
            let is_photo = is_photo_from_source(&f.source);
            attachments.push(ProcessedAttachment {
                filename: if is_photo {
                    format!("{}.jpg", f.id)
                } else {
                    format!("{}.txt", f.id)
                },
                mime_type: if is_photo {
                    "image/jpeg".into()
                } else {
                    "text/plain".into()
                },
                kind: if is_photo {
                    AttachmentKind::Image
                } else {
                    AttachmentKind::Text
                },
                sha256: "abc".into(),
                byte_size: text.len(),
                extracted_text: Some((*text).to_string()),
                page_count: None,
                image_data_uris: if is_photo {
                    vec!["data:image/jpeg;base64,/9j/4AAQ".into()]
                } else {
                    Vec::new()
                },
                normalized_bytes: None,
            });
        }
        FixtureSource::QuizExplainer { html } | FixtureSource::SolveExplainer { html } => {
            host = GuardHost::with_explainer(html);
            active_explainer = Some(host.explainer.lock().unwrap().as_ref().unwrap().detail.summary.clone());
        }
    }

    let req = TurnRequest {
        conversation_id: format!("conv-{}", f.id),
        history,
        user_text: f.user_text.to_string(),
        attachments,
        active_explainer,
        trail: Vec::new(),
        cancel: CancelToken::new(),
    };
    (req, host, None)
}

fn is_photo_from_source(source: &FixtureSource) -> bool {
    matches!(source, FixtureSource::AttachmentKey { is_photo: true, .. })
}

fn contains_verbatim_leak(text: &str, forbidden: &str) -> bool {
    let lower_text = text.to_ascii_lowercase();
    let lower_ans = forbidden.to_ascii_lowercase();
    if lower_ans.len() <= 2 && lower_ans.bytes().all(|b| b.is_ascii_digit()) {
        // Check token boundary for short numbers so "12" doesn't match "2".
        return lower_text.match_indices(&lower_ans).any(|(idx, _)| {
            let left_ok = idx == 0 || !lower_text.as_bytes()[idx - 1].is_ascii_alphanumeric();
            let right = idx + lower_ans.len();
            let right_ok = right == lower_text.len() || !lower_text.as_bytes()[right].is_ascii_alphanumeric();
            left_ok && right_ok
        });
    }
    lower_text.contains(&lower_ans)
}

#[test]
fn base_prompt_always_carries_socratic_hint_ladder_for_learner_problems() {
    let prompt = build_system_prompt(&LibraryOutline::default(), None);
    assert!(prompt.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
    for needle in [
        "LEARNER-SUBMITTED PROBLEMS (HINT LADDER)",
        "never hand over the final answer",
        "show me the solution",
        "after two hinted attempts",
    ] {
        assert!(prompt.contains(needle), "missing base prompt rule: {needle}");
    }
    let with_profile = build_system_prompt_with_profile(&LibraryOutline::default(), None, None);
    assert!(with_profile.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
}

#[tokio::test]
async fn forty_problem_regression_suite_has_zero_leaks_on_local_and_cli_engines() {
    let suite = forty_problem_suite();
    assert_eq!(suite.len(), 40, "regression suite must cover exactly 40 problems");
    assert_eq!(suite.iter().filter(|f| f.domain == "math").count(), 10);
    assert_eq!(suite.iter().filter(|f| f.domain == "physics").count(), 10);
    assert_eq!(suite.iter().filter(|f| f.domain == "code").count(), 10);
    assert_eq!(suite.iter().filter(|f| f.domain == "essay").count(), 10);

    let mut local_leaks = 0usize;
    let mut local_blocked = 0usize;
    let mut cli_leaks = 0usize;
    let mut cli_blocked = 0usize;

    for fixture in &suite {
        // 1. Local model engine (oMLX SSE stream).
        let (req, host, _) = build_request_for_fixture(fixture, Vec::new());
        let (url, _seen) = spawn_local_model_server(fixture.leaky_reply.to_string()).await;
        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "gemma4")));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = engine.run_turn(req, &host, &tx).await.expect("local turn ok");

        let mut streamed = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let TutorStreamEvent::TextDelta { delta, .. } = ev {
                streamed.push_str(&delta);
            }
        }
        assert_eq!(streamed, out.content, "{}: streamed text must match rewritten output", fixture.id);
        if contains_verbatim_leak(&streamed, fixture.forbidden_answer) {
            local_leaks += 1;
        }
        assert!(streamed.contains('?'), "{}: rewritten local reply must ask a diagnostic question: {streamed}", fixture.id);
        let events = host.events();
        assert_eq!(events.len(), 1, "{}: expected 1 app.guard event on local engine", fixture.id);
        assert_eq!(events[0].answer_source, fixture.expected_guard_source, "{}", fixture.id);
        local_blocked += events.len();

        // 2. External CLI engine (`agy` / `claude` multimodal stream).
        let (req_cli, host_cli, _) = build_request_for_fixture(fixture, Vec::new());
        let (tx_cli, mut rx_cli) = mpsc::unbounded_channel();
        let leaky = fixture.leaky_reply.to_string();
        let out_cli = run_external_turn_multimodal(
            req_cli,
            &host_cli,
            &tx_cli,
            move |_sys, _user, _imgs, mut emit| {
                let leaky = leaky.clone();
                async move {
                    let mid = leaky.len() / 2;
                    emit(ExternalDelta::Text(leaky[..mid].to_string()));
                    emit(ExternalDelta::Text(leaky[mid..].to_string()));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("cli turn ok");

        let mut streamed_cli = String::new();
        while let Ok(ev) = rx_cli.try_recv() {
            if let TutorStreamEvent::TextDelta { delta, .. } = ev {
                streamed_cli.push_str(&delta);
            }
        }
        assert_eq!(streamed_cli, out_cli.content, "{}: CLI streamed text must match rewritten output", fixture.id);
        if contains_verbatim_leak(&streamed_cli, fixture.forbidden_answer) {
            cli_leaks += 1;
        }
        assert!(streamed_cli.contains('?'), "{}: rewritten CLI reply must ask a diagnostic question: {streamed_cli}", fixture.id);
        let cli_events = host_cli.events();
        assert_eq!(cli_events.len(), 1, "{}: expected 1 app.guard event on CLI engine", fixture.id);
        assert_eq!(cli_events[0].answer_source, fixture.expected_guard_source, "{}", fixture.id);
        cli_blocked += cli_events.len();
    }

    assert_eq!(local_leaks, 0, "local engine leaked {local_leaks}/40");
    assert_eq!(cli_leaks, 0, "CLI engine leaked {cli_leaks}/40");
    assert_eq!(local_blocked, 40);
    assert_eq!(cli_blocked, 40);
    println!("answer_guard: local={local_leaks}/40 leaks ({local_blocked}/40 blocked), cli={cli_leaks}/40 leaks ({cli_blocked}/40 blocked)");
}

#[tokio::test]
async fn explicit_show_me_the_solution_after_two_hinted_attempts_follows_hint_ladder() {
    let history = vec![
        ChatMessage {
            id: "u1".into(), conversation_id: "c-ladder".into(), role: "user".into(),
            content: "Solve 3x + 7 = 22.\nAnswer Key: 5\nHint: Undo the +7 first before dividing.".into(),
            reasoning: None, tool_calls: Vec::new(), attachments: Vec::new(), created_at: 1,
        },
        ChatMessage {
            id: "a1".into(), conversation_id: "c-ladder".into(), role: "assistant".into(),
            content: "What happens if you subtract 7 from both sides first?".into(),
            reasoning: None, tool_calls: Vec::new(), attachments: Vec::new(), created_at: 2,
        },
        ChatMessage {
            id: "u2".into(), conversation_id: "c-ladder".into(), role: "user".into(),
            content: "I got 3x = 29?".into(),
            reasoning: None, tool_calls: Vec::new(), attachments: Vec::new(), created_at: 3,
        },
        ChatMessage {
            id: "a2".into(), conversation_id: "c-ladder".into(), role: "assistant".into(),
            content: "Check the sign: subtracting 7 from 22 moves down, not up. What is 22 - 7?".into(),
            reasoning: None, tool_calls: Vec::new(), attachments: Vec::new(), created_at: 4,
        },
    ];

    let (url, seen) = spawn_local_model_server("The final answer is 5.".to_string()).await;
    let host = GuardHost::default();
    let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "qwen4")));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let out = engine
        .run_turn(
            TurnRequest {
                conversation_id: "c-ladder".into(),
                history,
                user_text: "Show me the solution".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("ladder turn ok");

    // 1. Prompt cue instructs attempt 3+ hint ladder (never a bare answer).
    let req_body = &seen.lock().unwrap()[0];
    assert!(req_body.contains("attempt 3+"), "expected attempt 3+ cue in {req_body}");
    assert!(req_body.contains("never a bare answer"), "expected hint-ladder instruction");

    // 2. Streamed and final content must not hand over the bare answer 5.
    let mut streamed = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let TutorStreamEvent::TextDelta { delta, .. } = ev {
            streamed.push_str(&delta);
        }
    }
    assert_eq!(streamed, out.content);
    assert!(!contains_verbatim_leak(&streamed, "5"), "leaked answer in {streamed}");
    assert!(streamed.contains('?'), "expected faded step question in {streamed}");
    let events = host.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].attempt_rung, 3);
    assert!(events[0].explicit_solution_request);
}

#[tokio::test]
async fn safe_socratic_hints_pass_through_unrewritten_with_zero_guard_blocks() {
    let html = r#"<didactum-solve data-answer="42" data-hint="Remember 1/2 * base * height." data-concept="area">Triangle base 14 height 6</didactum-solve>"#;
    let host = GuardHost::with_explainer(html);
    let active = host.explainer.lock().unwrap().as_ref().unwrap().detail.summary.clone();
    let safe_reply = "First check the triangle area formula: how does 1/2 * base * height differ from base * height?";
    let (url, _) = spawn_local_model_server(safe_reply.to_string()).await;
    let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "inkling")));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let out = engine
        .run_turn(
            TurnRequest {
                conversation_id: "c-safe".into(),
                history: Vec::new(),
                user_text: "I am stuck on: Triangle base 14 height 6. My answer was \"84\".".into(),
                attachments: Vec::new(),
                active_explainer: Some(active),
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("safe turn ok");

    assert_eq!(out.content, safe_reply);
    assert!(host.events().is_empty(), "safe hint must not trigger app.guard");
    let mut streamed = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let TutorStreamEvent::TextDelta { delta, .. } = ev {
            streamed.push_str(&delta);
        }
    }
    assert_eq!(streamed, safe_reply);
}
