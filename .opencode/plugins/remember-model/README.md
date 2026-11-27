# Remember model

Plugin local OpenCode V2 pour ce projet, chargé automatiquement depuis
`.opencode/plugins/remember-model`.

## Fonctionnement

- Enregistre le modèle utilisé par la boucle principale d'une session dans
  `.opencode/last-model.json` (provider, modèle, variante).
- Utilise ce modèle comme défaut du projet pour les nouvelles sessions.
- Restaure aussi sa variante avant le premier prompt lorsque la session n'a
  aucun modèle explicite.
- Respecte les choix explicites, les sessions reprises et les forks.
- Ignore les sous-agents, les autres projets, la génération du titre,
  la compaction et les générations transitoires.
- Si le modèle n'est plus disponible, conserve le défaut OpenCode. Si seule
  la variante a disparu, utilise le modèle sans cette variante.

Le dernier modèle **utilisé pour une requête** est mémorisé : sélectionner un
modèle sans envoyer de message ne modifie pas le fichier. Si plusieurs sessions
sont actives, la dernière requête principale observée gagne. L'enregistrement
précède la réponse ; il n'exige pas que celle-ci réussisse.

Le fichier est local et ignoré par Git. Le plugin ne réécrit ni la configuration
globale ni `opencode.json(c)`. Son défaut projet prime sur le défaut configuré,
mais pas sur les sélections explicites de sessions ou d'agents.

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
