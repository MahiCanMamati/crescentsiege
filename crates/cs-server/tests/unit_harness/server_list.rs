use super::*;

/// SES-005: the population band of a world in `ServerList`: `low` below a third of its
/// `capacity` of characters in the world, `medium` below two thirds, `high` below the capacity
/// and `full` at or above it. With a capacity of six, two and four characters sit on the edges.
#[tokio::test]
async fn ses_005_the_population_band_follows_the_thirds_of_the_world_capacity() {
    let _timed = Timed::start("server_list_bands");
    let release = synthetic_release::build(&[]);
    let mut config = config(&release);
    config.worlds[0].capacity = 6;
    let harness = Harness::start(config).await.unwrap();
    let names = ["Listener", "Entrant1", "Entrant2", "Entrant3", "Entrant4"];
    let mut characters = Vec::new();
    for name in names {
        characters.push(seed(&harness, Seed::at(name, 1, [20.0, 0.0, 4.0])).await);
    }
    let mut login = harness.connect().unwrap();
    login.hello(hello(Role::Login)).await.unwrap().unwrap();
    login.login(names[0], PASSWORD).await.unwrap().unwrap();
    let band = |list: cs_bot::proto::ServerList| {
        list.worlds
            .iter()
            .find(|world| world.id == WORLD)
            .map(|world| world.population)
    };

    let mut bands = vec![(0, band(login.server_list().await.unwrap()))];
    let mut entered = Vec::new();
    for (index, (name, character)) in names.iter().zip(&characters).enumerate().skip(1) {
        entered.push(enter(&harness, name, *character).await.0);
        bands.push((index, band(login.server_list().await.unwrap())));
    }
    let occupants = harness.fill_world_for_test(WORLD).unwrap();
    bands.push((6, band(login.server_list().await.unwrap())));
    use WorldPopulation::{Full, High, Low, Medium};
    assert_eq!(
        bands,
        [
            (0, Some(Low)),
            (1, Some(Low)),
            (2, Some(Medium)),
            (3, Some(Medium)),
            (4, Some(High)),
            (6, Some(Full)),
        ]
    );
    drop(occupants);
    drop(entered);
    harness.shutdown().await.unwrap();
}
