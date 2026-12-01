mod daily_report;
mod import;
mod inspire;
mod send_newsletter;

use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("inspire").hourly();
    schedule.command("shop:daily-report").every_minute();
}
