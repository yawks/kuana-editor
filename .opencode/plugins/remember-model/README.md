# Remember model

Plugin local OpenCode V2 pour ce projet, chargé automatiquement depuis
`.opencode/plugins/remember-model`.

## Fonctionnement

- Enregistre les changements de modèle (`session.model.selected`) dans
  `.opencode/last-model.json` (provider, modèle, variante), sans attendre un message.
- Surveille ce fichier pour synchroniser les instances du plugin et le relit
  avant le premier prompt.
- Utilise ce modèle comme défaut du projet pour les nouvelles sessions.
- Restaure aussi sa variante avant le premier prompt lorsque la session n'a
  aucun modèle explicite.
- Respecte les choix explicites, les sessions reprises et les forks.
- Ignore les sous-agents, les autres projets, la génération du titre,
  la compaction et les générations transitoires.
- Retire du catalogue les modèles gratuits des providers `opencode` et
  `opencode-go` (tous leurs paliers ont un prix d'entrée nul).
- Si le modèle mémorisé n'est plus disponible lors du premier prompt, signale
  une erreur au lieu de basculer silencieusement. Si seule la variante a disparu,
  utilise le modèle sans cette variante.

Le dernier modèle **sélectionné** est mémorisé : un message dans une ancienne
conversation ne remplace pas un choix plus récent. Les replis gratuits ne sont
jamais enregistrés. En l'absence de mémoire, la première requête principale avec
un modèle disponible et autorisé initialise le fichier.

Le fichier est local et ignoré par Git. Le plugin ne réécrit ni la configuration
globale ni `opencode.json(c)`. Le fichier projet `.opencode/opencode.json` fixe
`openai/gpt-6.1-sol-fast` comme défaut initial, notamment avant le chargement
complet du plugin. Son défaut mémorisé prime sur ce défaut configuré,
mais pas sur les sélections explicites de sessions ou d'agents.

Une session qui avait explicitement choisi un modèle gratuit devra sélectionner
un modèle autorisé avant de continuer. Le plugin est propre à ce dépôt : il ne
modifie pas le comportement des autres projets ouverts dans Kuana.

## Installation et tests

Depuis ce dossier :

```sh
npm ci --ignore-scripts
npm test
```

OpenCode recharge automatiquement les plugins ; `/reload` permet de forcer
le rechargement. `opencode plugin list`, exécuté à la racine du projet,
doit afficher `kuana.remember-model`.

Pour oublier le choix enregistré, supprimer uniquement
`.opencode/last-model.json`, puis lancer `/reload`.

Le défaut du catalogue ne conserve pas les variantes dans OpenCode V2 : la
variante est donc appliquée avant le premier prompt, et pas dès l'affichage
d'une nouvelle session vide.
