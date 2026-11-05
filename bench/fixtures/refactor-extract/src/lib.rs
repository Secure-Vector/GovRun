/// A plain-text price report for up to ten items.
pub fn render_report(items: &[u64]) -> String {
    let mut out = String::new();
    let mut total = 0u64;
    // alpha
    let alpha_qty = items.get(0).copied().unwrap_or(0);
    let alpha_price = 10 * alpha_qty;
    let mut alpha_line = String::new();
    alpha_line.push_str("alpha");
    alpha_line.push_str(": ");
    alpha_line.push_str(&alpha_qty.to_string());
    alpha_line.push_str(" x ");
    alpha_line.push_str(&(10).to_string());
    alpha_line.push_str(" = ");
    alpha_line.push_str(&alpha_price.to_string());
    out.push_str(&alpha_line);
    out.push('\n');
    total += alpha_price;
    // bravo
    let bravo_qty = items.get(1).copied().unwrap_or(0);
    let bravo_price = 11 * bravo_qty;
    let mut bravo_line = String::new();
    bravo_line.push_str("bravo");
    bravo_line.push_str(": ");
    bravo_line.push_str(&bravo_qty.to_string());
    bravo_line.push_str(" x ");
    bravo_line.push_str(&(11).to_string());
    bravo_line.push_str(" = ");
    bravo_line.push_str(&bravo_price.to_string());
    out.push_str(&bravo_line);
    out.push('\n');
    total += bravo_price;
    // charlie
    let charlie_qty = items.get(2).copied().unwrap_or(0);
    let charlie_price = 12 * charlie_qty;
    let mut charlie_line = String::new();
    charlie_line.push_str("charlie");
    charlie_line.push_str(": ");
    charlie_line.push_str(&charlie_qty.to_string());
    charlie_line.push_str(" x ");
    charlie_line.push_str(&(12).to_string());
    charlie_line.push_str(" = ");
    charlie_line.push_str(&charlie_price.to_string());
    out.push_str(&charlie_line);
    out.push('\n');
    total += charlie_price;
    // delta
    let delta_qty = items.get(3).copied().unwrap_or(0);
    let delta_price = 13 * delta_qty;
    let mut delta_line = String::new();
    delta_line.push_str("delta");
    delta_line.push_str(": ");
    delta_line.push_str(&delta_qty.to_string());
    delta_line.push_str(" x ");
    delta_line.push_str(&(13).to_string());
    delta_line.push_str(" = ");
    delta_line.push_str(&delta_price.to_string());
    out.push_str(&delta_line);
    out.push('\n');
    total += delta_price;
    // echo
    let echo_qty = items.get(4).copied().unwrap_or(0);
    let echo_price = 14 * echo_qty;
    let mut echo_line = String::new();
    echo_line.push_str("echo");
    echo_line.push_str(": ");
    echo_line.push_str(&echo_qty.to_string());
    echo_line.push_str(" x ");
    echo_line.push_str(&(14).to_string());
    echo_line.push_str(" = ");
    echo_line.push_str(&echo_price.to_string());
    out.push_str(&echo_line);
    out.push('\n');
    total += echo_price;
    // foxtrot
    let foxtrot_qty = items.get(5).copied().unwrap_or(0);
    let foxtrot_price = 15 * foxtrot_qty;
    let mut foxtrot_line = String::new();
    foxtrot_line.push_str("foxtrot");
    foxtrot_line.push_str(": ");
    foxtrot_line.push_str(&foxtrot_qty.to_string());
    foxtrot_line.push_str(" x ");
    foxtrot_line.push_str(&(15).to_string());
    foxtrot_line.push_str(" = ");
    foxtrot_line.push_str(&foxtrot_price.to_string());
    out.push_str(&foxtrot_line);
    out.push('\n');
    total += foxtrot_price;
    // golf
    let golf_qty = items.get(6).copied().unwrap_or(0);
    let golf_price = 16 * golf_qty;
    let mut golf_line = String::new();
    golf_line.push_str("golf");
    golf_line.push_str(": ");
    golf_line.push_str(&golf_qty.to_string());
    golf_line.push_str(" x ");
    golf_line.push_str(&(16).to_string());
    golf_line.push_str(" = ");
    golf_line.push_str(&golf_price.to_string());
    out.push_str(&golf_line);
    out.push('\n');
    total += golf_price;
    // hotel
    let hotel_qty = items.get(7).copied().unwrap_or(0);
    let hotel_price = 17 * hotel_qty;
    let mut hotel_line = String::new();
    hotel_line.push_str("hotel");
    hotel_line.push_str(": ");
    hotel_line.push_str(&hotel_qty.to_string());
    hotel_line.push_str(" x ");
    hotel_line.push_str(&(17).to_string());
    hotel_line.push_str(" = ");
    hotel_line.push_str(&hotel_price.to_string());
    out.push_str(&hotel_line);
    out.push('\n');
    total += hotel_price;
    // india
    let india_qty = items.get(8).copied().unwrap_or(0);
    let india_price = 18 * india_qty;
    let mut india_line = String::new();
    india_line.push_str("india");
    india_line.push_str(": ");
    india_line.push_str(&india_qty.to_string());
    india_line.push_str(" x ");
    india_line.push_str(&(18).to_string());
    india_line.push_str(" = ");
    india_line.push_str(&india_price.to_string());
    out.push_str(&india_line);
    out.push('\n');
    total += india_price;
    // juliet
    let juliet_qty = items.get(9).copied().unwrap_or(0);
    let juliet_price = 19 * juliet_qty;
    let mut juliet_line = String::new();
    juliet_line.push_str("juliet");
    juliet_line.push_str(": ");
    juliet_line.push_str(&juliet_qty.to_string());
    juliet_line.push_str(" x ");
    juliet_line.push_str(&(19).to_string());
    juliet_line.push_str(" = ");
    juliet_line.push_str(&juliet_price.to_string());
    out.push_str(&juliet_line);
    out.push('\n');
    total += juliet_price;
    out.push_str(&format!("total = {total}\n"));
    out
}
