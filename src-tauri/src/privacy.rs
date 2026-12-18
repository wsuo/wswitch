fn mask_segment(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    match chars.len() {
        0 => String::new(),
        1 => "*".to_string(),
        2 => format!("{}*", chars[0]),
        _ => format!("{}***", chars[0]),
    }
}

fn mask_domain(domain: &str) -> String {
    let segments: Vec<&str> = domain.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return "***".to_string();
    }
    if segments.len() == 1 {
        return mask_segment(segments[0]);
    }
    let first_chars: Vec<char> = segments[0].chars().collect();
    let masked_host = if first_chars.len() <= 1 {
        "*".to_string()
    } else {
        format!("{}***", first_chars[0])
    };
    format!("{masked_host}.{}", segments[segments.len() - 1])
}

pub fn mask_email(email: &str) -> String {
    let trimmed = email.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.split_once('@') {
        Some((local, domain)) => {
            let local_chars: Vec<char> = local.chars().collect();
            let masked_local = match local_chars.len() {
                0 => "***".to_string(),
                1 => "*".to_string(),
                _ => format!("{}***", local_chars[0]),
            };
            format!("{masked_local}@{}", mask_domain(domain))
        }
        None => mask_name(trimmed),
    }
}

pub fn mask_name(name: &str) -> String {
    let trimmed = name.trim();
    mask_segment(trimmed)
}

pub fn mask_label(s: &str, enabled: bool) -> String {
    if !enabled {
        return s.to_string();
    }
    if s.contains('@') {
        mask_email(s)
    } else {
        mask_name(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_standard_and_short_emails() {
        assert_eq!(mask_email("zhangsan@gmail.com"), "z***@g***.com");
        assert_eq!(mask_email("  ab@xy.io "), "a***@x***.io");
        assert_eq!(mask_email("a@b.com"), "*@*.com");
        assert_eq!(mask_email("@gmail.com"), "***@g***.com");
        assert_eq!(mask_email("user@"), "u***@***");
        assert_eq!(mask_email("user@localhost"), "u***@l***");
        assert_eq!(mask_email(""), "");
    }

    #[test]
    fn masks_utf8_chinese_emails_and_names_safely() {
        assert_eq!(mask_email("张三丰@例子.中国"), "张***@例***.中国");
        assert_eq!(mask_email("中@例.公司"), "*@*.公司");
        assert_eq!(mask_name("张三丰"), "张***");
        assert_eq!(mask_name("张三"), "张*");
        assert_eq!(mask_name("张"), "*");
        assert_eq!(mask_name("   "), "");
        assert_eq!(mask_name("ab"), "a*");
        assert_eq!(mask_name("a"), "*");
        assert_eq!(mask_name("OpenAI Official"), "O***");
    }

    #[test]
    fn masks_non_email_and_respects_enabled_flag() {
        assert_eq!(mask_email("plain-label"), "p***");
        assert_eq!(mask_label("zhangsan@gmail.com", false), "zhangsan@gmail.com");
        assert_eq!(mask_label("zhangsan@gmail.com", true), "z***@g***.com");
        assert_eq!(mask_label("我的主力号", false), "我的主力号");
        assert_eq!(mask_label("我的主力号", true), "我***");
    }
}
