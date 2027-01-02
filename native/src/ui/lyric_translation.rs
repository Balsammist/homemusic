use serde_json::{Value, json};
use std::time::Duration;

pub(super) const LANGUAGES: &[&str] = &[
    "Русский",
    "Английский",
    "Немецкий",
    "Французский",
    "Испанский",
    "Итальянский",
    "Португальский",
    "Украинский",
    "Японский",
    "Корейский",
    "Китайский",
];
const CODES: &[&str] = &[
    "RU", "EN-US", "DE", "FR", "ES", "IT", "PT-BR", "UK", "JA", "KO", "ZH-HANS",
];

pub(super) fn translate(agent: &ureq::Agent, lines: &[String]) -> Result<Vec<String>, String> {
    let settings = Value::Object(crate::config::read_settings().unwrap_or_default());
    let key = settings["lyrics_deepl_key"]
        .as_str()
        .filter(|key| !key.is_empty())
        .ok_or("Введите ключ DeepL в настройках текста.")?;
    let url = if key.ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate"
    } else {
        "https://api.deepl.com/v2/translate"
    };
    let language = settings["lyrics_translate_language"].as_u64().unwrap_or(0) as usize;
    let target = CODES.get(language).copied().unwrap_or(CODES[0]);
    let format = settings["lyrics_translate_formality"].as_u64().unwrap_or(0);
    let formality = match format {
        1 => "prefer_less",
        2 => "prefer_more",
        _ => "default",
    };
    translate_batches(lines, target, formality, |body| {
        let mut response = agent
            .post(url)
            .header("Authorization", &format!("DeepL-Auth-Key {key}"))
            .config()
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .send_json(body)
            .map_err(|error| match error {
                ureq::Error::StatusCode(403) => "DeepL отклонил ключ API.",
                ureq::Error::StatusCode(429 | 456) => "DeepL ограничил запросы или исчерпал квоту.",
                _ => "Не удалось получить перевод от DeepL.",
            })?;
        response
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_json()
            .map_err(|_| "DeepL вернул некорректный ответ.".into())
    })
}

fn translate_batches(
    lines: &[String],
    target: &str,
    formality: &str,
    mut send: impl FnMut(Value) -> Result<Value, String>,
) -> Result<Vec<String>, String> {
    let mut translated = vec![String::new(); lines.len()];
    let requested: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .collect();
    for chunk in requested.chunks(30) {
        let text: Vec<_> = chunk.iter().map(|(_, text)| text.as_str()).collect();
        let body = json!({ "text": text, "target_lang": target, "formality": formality });
        let size = serde_json::to_vec(&body)
            .map_err(|_| "Не удалось подготовить текст.")?
            .len();
        if size > 120 * 1024 {
            return Err("Слишком большой фрагмент для перевода.".into());
        }
        let payload = send(body)?;
        let results = payload["translations"]
            .as_array()
            .filter(|items| items.len() == chunk.len())
            .ok_or("DeepL вернул неполный перевод.")?;
        for ((index, _), result) in chunk.iter().zip(results) {
            translated[*index] = result["text"]
                .as_str()
                .ok_or("Некорректная строка перевода.")?
                .into();
        }
    }
    Ok(translated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translations_keep_line_numbers_across_batches_and_skipped_gaps() {
        let mut lines: Vec<_> = (0..64).map(|n| format!("Проба {n}")).collect();
        for i in [0, 15, 31, 32, 63] {
            lines[i] = " ".into();
        }
        let mut batches = Vec::new();
        let result = translate_batches(&lines, "EN-US", "prefer_less", |body| {
            assert_eq!(body["target_lang"], "EN-US");
            assert_eq!(body["formality"], "prefer_less");
            let input = body["text"].as_array().unwrap();
            batches.push(input.len());
            let output: Vec<_> = input.iter().map(|v| {
                json!({"text": v.as_str().unwrap().replace("Проба", "Test")})
            }).collect();
            Ok(json!({"translations": output}))
        }).unwrap();
        assert_eq!(batches, [30, 29]);
        assert_eq!(result.len(), lines.len());
        for (i, text) in result.iter().enumerate() {
            assert_eq!(text, &lines[i].trim().replace("Проба", "Test"));
        }
    }

    #[test]
    fn incomplete_or_invalid_batches_never_shift_other_lines() {
        let lines = vec!["Один".into(), "Два".into()];
        for reply in [
            json!({"translations": [{"text": "One"}]}),
            json!({"translations": [{"text": "One"}, {"text": null}]}),
        ] {
            assert!(translate_batches(&lines, "EN-US", "default", |_| Ok(reply.clone())).is_err());
        }
        let too_long = vec!["а".repeat(62 * 1024)];
        assert!(translate_batches(&too_long, "RU", "default", |_| panic!("oversized request")).is_err());
    }
}
