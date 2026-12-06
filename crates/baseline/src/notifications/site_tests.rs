//! Several sites: the sweep runs for the install and files each event's notifications under
//! the site it happened on, to the people who hold a role there.

use crate::admin::content::site_tests::item;
use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::content::Actor;
use crate::content::items::{self, TransitionInput};
use crate::content::workflow::Action;
use crate::sites::tests::two;
use uuid::Uuid;

#[tokio::test]
async fn the_sweep_files_notifications_under_their_site() {
    let t = two().await;
    // Start the cursor now.
    super::sweep(&t.db).await.unwrap();
    // Someone else submits a page on each site; the load-test administrator reviews A only.
    let author = Actor::system(Uuid::now_v7());
    let a1 = item(&t, t.a, "Alder harbour", "/alder-harbour", false).await;
    let b1 = item(&t, t.b, "Parks trail", "/parks-trail", false).await;
    for (site, id) in [(t.a, a1), (t.b, b1)] {
        crate::sites::scope(
            site,
            items::transition(&t.db, &author, id, TransitionInput::action(Action::Submit)),
        )
        .await
        .unwrap()
        .1
        .send();
    }
    super::sweep(&t.db).await.unwrap();
    let got: Vec<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT title, site_id FROM notification WHERE principal_id = $1 AND kind = 'review'
          ORDER BY title",
    )
    .bind(LOADTEST_ADMIN_ID)
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert_eq!(got.len(), 1, "a reviewer of A only hears about A: {got:?}");
    assert!(got[0].0.contains("Alder harbour"));
    assert_eq!(got[0].1, Some(t.a));

    // Once they review B too, B's next submit reaches them, filed under B.
    t.admin_of(t.b).await;
    let b2 = item(&t, t.b, "Parks lake", "/parks-lake", false).await;
    crate::sites::scope(
        t.b,
        items::transition(&t.db, &author, b2, TransitionInput::action(Action::Submit)),
    )
    .await
    .unwrap()
    .1
    .send();
    super::sweep(&t.db).await.unwrap();
    let site: Option<Uuid> = sqlx::query_scalar(
        "SELECT site_id FROM notification WHERE principal_id = $1 AND title LIKE '%Parks lake%'",
    )
    .bind(LOADTEST_ADMIN_ID)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(site, Some(t.b));
}
