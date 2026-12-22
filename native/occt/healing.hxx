// OpenCASCADE's shape healing with its slowest part done ahead of time, on
// every core.
//
// A STEP file need not say where each edge of a face runs across the face's
// surface, and Siemens NX never does. OpenCASCADE then works it out while it
// heals each shape it has read: ShapeFix_Edge::FixAddPCurve projects the
// edge's curve onto the surface, an edge at a time, on one core. On a big
// assembly that is most of the import.
//
// Each face's projections depend on that face alone, so they can be worked
// out side by side. What must not change is what the healing makes of them:
// it goes through the faces in order, and an edge two faces share leaves the
// first a little different (its tolerance, its vertices') for the second. So
// the healing itself is OpenCASCADE's, in OpenCASCADE's order, on one core;
// only when it asks its projector for a curve is the answer there already.
//
//   1. foresee: every face with an edge to project is copied - its wires and
//      edges, not their curves or its surface, which are only read - and its
//      edges are put in order and projected as the healing will do it, by
//      the same classes, writing down each question and its answer (Recorder).
//   2. heal: ShapeFix_Shape as OpenCASCADE's own "FixShape" step runs it,
//      but with a projector that knows those answers (Player). It gives one
//      only for the very question it was written down for: the same curve,
//      range, surface and precision, in the same place in the face's order.
//      From the first question that differs, that face is projected as
//      OpenCASCADE would have.
//
// The shapes are therefore the ones OpenCASCADE makes alone, to the bit, and
// the document's names, colours and layers find them as they always did.
//
// It takes the place of OpenCASCADE's "FixShape" step in ShapeProcess's
// table of steps, which keeps the first step registered under a name.
// Written against OpenCASCADE 7.9 and 8.0.1.

#ifndef TEQUILA_OCCT_HEALING_HXX
#define TEQUILA_OCCT_HEALING_HXX

#include "crew.hxx"

#include <BRep_Builder.hxx>
#include <BRep_Tool.hxx>
#include <Geom2d_Curve.hxx>
#include <Geom_BSplineCurve.hxx>
#include <Geom_BSplineSurface.hxx>
#include <Geom_BezierCurve.hxx>
#include <Geom_BezierSurface.hxx>
#include <Geom_Curve.hxx>
#include <Geom_OffsetCurve.hxx>
#include <Geom_OffsetSurface.hxx>
#include <Geom_Plane.hxx>
#include <Geom_RectangularTrimmedSurface.hxx>
#include <Geom_Surface.hxx>
#include <Geom_SweptSurface.hxx>
#include <Geom_TrimmedCurve.hxx>
#include <Message_ProgressScope.hxx>
#include <NCollection_DataMap.hxx>
#include <NCollection_IndexedMap.hxx>
#include <Precision.hxx>
#include <ShapeAnalysis_Edge.hxx>
#include <ShapeAnalysis_Surface.hxx>
#include <ShapeBuild_ReShape.hxx>
#include <ShapeConstruct_ProjectCurveOnSurface.hxx>
#include <ShapeExtend_MsgRegistrator.hxx>
#include <ShapeFix.hxx>
#include <ShapeFix_Edge.hxx>
#include <ShapeFix_Face.hxx>
#include <ShapeFix_Shape.hxx>
#include <ShapeFix_Shell.hxx>
#include <ShapeFix_Solid.hxx>
#include <ShapeFix_Wire.hxx>
#include <ShapeProcess.hxx>
#include <ShapeProcess_ShapeContext.hxx>
#include <ShapeProcess_UOperator.hxx>
#include <Standard_Failure.hxx>
#include <Standard_Version.hxx>
#include <TopExp.hxx>
#include <TopExp_Explorer.hxx>
#include <TopTools_ShapeMapHasher.hxx>
#include <TopoDS.hxx>
#include <TopoDS_Edge.hxx>
#include <TopoDS_Face.hxx>
#include <TopoDS_Iterator.hxx>
#include <TopoDS_Wire.hxx>

#include <algorithm>
#include <cmath>
#include <functional>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

namespace healing {

#if OCC_VERSION_MAJOR < 8
template <class T> using Handle_ = opencascade::handle<T>;
// 7.9 may hand back a 3D curve of its own; it is only asked to in a mode
// the healing never sets.
using CurveArgument = Handle_<Geom_Curve>&;
#else
template <class T> using Handle_ = occ::handle<T>;
using CurveArgument = const Handle_<Geom_Curve>&;
#endif

using CurveProjector = ShapeConstruct_ProjectCurveOnSurface;
using ShapeSet       = NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher>;
using ShapeMap       = NCollection_DataMap<TopoDS_Shape, TopoDS_Shape, TopTools_ShapeMapHasher>;

// A curve the healing asks to have projected, and the answer.
struct Projection
{
  Handle_<Geom_Curve>   curve;
  double                first = 0.0, last = 0.0, tol_first = 0.0, tol_last = 0.0, precision = 0.0;
  bool                  done = false;
  Handle_<Geom2d_Curve> answer;
};

// A face's projections, in the order the healing asks for them.
struct FaceProjections
{
  // The surface has a point where a whole edge of it meets (a cone's tip, a
  // sphere's pole). Only there do the tolerances of the edge's ends matter
  // to its projection, and those are what earlier faces change.
  bool                    pointed = false;
  std::vector<Projection> asked;
};

using Foreseen = std::unordered_map<const Geom_Surface*, FaceProjections>;

// Projects as OpenCASCADE does and writes down what it was asked.
class Recorder : public CurveProjector
{
public:
  explicit Recorder(FaceProjections& into) : myInto(into) {}

  void Init(const Handle_<Geom_Surface>& surface, const double precision) override { CurveProjector::Init(surface, precision); }

  void Init(const Handle_<ShapeAnalysis_Surface>& surface, const double precision) override
  {
    myPrecisionAsked = precision;
    CurveProjector::Init(surface, precision);
  }

  bool Perform(CurveArgument curve, const double first, const double last, Handle_<Geom2d_Curve>& answer, const double tol_first,
               const double tol_last) override
  {
    Projection asked;
    asked.curve     = curve;
    asked.first     = first;
    asked.last      = last;
    asked.tol_first = tol_first;
    asked.tol_last  = tol_last;
    asked.precision = myPrecisionAsked;
    asked.done      = CurveProjector::Perform(curve, first, last, answer, tol_first, tol_last);
    // A curve that runs through one of the surface's points (DONE4) is
    // split there by the healing, and one that comes with a 3D curve of its
    // own (DONE3) changes the edge: from there on the face is left to it.
    myOpen = myOpen && !answer.IsNull() && !Status(ShapeExtend_DONE4) && !Status(ShapeExtend_DONE3) && asked.curve == curve;
    if (myOpen)
    {
      asked.answer = answer;
      myInto.asked.push_back(asked);
    }
    return asked.done;
  }

private:
  FaceProjections& myInto;
  double           myPrecisionAsked = 0.0;
  bool             myOpen           = true;
};

// Answers from what was foreseen, and projects where it cannot.
class Player : public CurveProjector
{
public:
  explicit Player(Foreseen& foreseen) : myForeseen(foreseen) {}

  void Init(const Handle_<Geom_Surface>& surface, const double precision) override { CurveProjector::Init(surface, precision); }

  void Init(const Handle_<ShapeAnalysis_Surface>& surface, const double precision) override
  {
    if (surface != mySurface)
    {
      mySurface = surface;
      myFace    = nullptr;
      myNext    = 0;
      const auto found = surface.IsNull() ? myForeseen.end() : myForeseen.find(surface->Surface().get());
      if (found != myForeseen.end())
      {
        myFace = &found->second;
        // Its status is the last face's until it projects something: asked
        // for nothing on no surface, it says only that.
        Handle_<Geom_Curve>   none;
        Handle_<Geom2d_Curve> nothing;
        CurveProjector::Init(Handle_<ShapeAnalysis_Surface>(), precision);
        CurveProjector::Perform(none, 0.0, 1.0, nothing, -1.0, -1.0);
      }
    }
    myPrecisionAsked = precision;
    CurveProjector::Init(surface, precision);
  }

  bool Perform(CurveArgument curve, const double first, const double last, Handle_<Geom2d_Curve>& answer, const double tol_first,
               const double tol_last) override
  {
    if (myFace)
    {
      if (myNext < myFace->asked.size())
      {
        Projection& next = myFace->asked[myNext];
        if (next.curve == curve && next.first == first && next.last == last && next.precision == myPrecisionAsked
            && (!myFace->pointed || (next.tol_first == tol_first && next.tol_last == tol_last)))
        {
          ++myNext;
          answer = next.answer;
          return next.done;
        }
      }
      // Its projector begins an edge from where the last one ended: the
      // edges answered so far are projected after all, for that.
      catch_up();
    }
    return CurveProjector::Perform(curve, first, last, answer, tol_first, tol_last);
  }

private:
  void catch_up()
  {
    for (size_t i = 0; i < myNext; ++i)
    {
      const Projection&     asked = myFace->asked[i];
      Handle_<Geom_Curve>   curve = asked.curve;
      Handle_<Geom2d_Curve> again;
      CurveProjector::Init(mySurface, asked.precision);
      CurveProjector::Perform(curve, asked.first, asked.last, again, asked.tol_first, asked.tol_last);
    }
    CurveProjector::Init(mySurface, myPrecisionAsked);
    myFace = nullptr;
  }

  Foreseen&                      myForeseen;
  Handle_<ShapeAnalysis_Surface> mySurface;
  FaceProjections*               myFace           = nullptr;
  size_t                         myNext           = 0;
  double                         myPrecisionAsked = 0.0;
};

// ShapeFix_Edge makes its own projector and has no way to be given another;
// a class derived from it may name the member that holds it.
struct EdgeFixer : ShapeFix_Edge
{
  static void project_with(ShapeFix_Edge& fixer, const Handle_<CurveProjector>& projector) { fixer.*(&EdgeFixer::myProjector) = projector; }
};

// The healing's record of what it has replaced, asked at every turn for a
// shape with its replacements put in. OpenCASCADE builds the answer before it
// knows whether there is anything to put in: a copy of the shape and of every
// wire and edge in it, thrown away when nothing had changed. The search for
// edges of a wire that cross asks it for the whole face once per wire, so a
// plate with a thousand holes was copied a thousand times over. This one
// looks first, and builds only what has something replaced in it.
class Replacements : public ShapeBuild_ReShape
{
public:
  using ShapeBuild_ReShape::Apply;

  TopoDS_Shape Apply(const TopoDS_Shape& shape, const TopAbs_ShapeEnum until) override
  {
    if (shape.IsNull() || replaced_within(shape, until))
    {
      return ShapeBuild_ReShape::Apply(shape, until);
    }
    // For the status it leaves: nothing done.
    ShapeBuild_ReShape::Apply(TopoDS_Shape(), until);
    return shape;
  }

  void Clear() override
  {
    myReplaced.clear();
    ShapeBuild_ReShape::Clear();
  }

protected:
  // Every replacement is recorded through here.
  void replace(const TopoDS_Shape& shape, const TopoDS_Shape& by, const TReplacementKind kind) override
  {
    if (!shape.IsNull())
    {
      myReplaced.insert(shape.TShape().get());
    }
    ShapeBuild_ReShape::replace(shape, by, kind);
  }

private:
  bool replaced_within(const TopoDS_Shape& shape, const TopAbs_ShapeEnum until) const
  {
    if (myReplaced.count(shape.TShape().get()) != 0)
    {
      return true;
    }
    const TopAbs_ShapeEnum kind = shape.ShapeType();
    if (kind >= until || kind == TopAbs_VERTEX)
    {
      return false;
    }
    for (TopoDS_Iterator part(shape, false, false); part.More(); part.Next())
    {
      if (replaced_within(part.Value(), until))
      {
        return true;
      }
    }
    return false;
  }

  // Should one be freed and its place taken by another, that one is copied
  // for nothing, as they all were.
  std::unordered_set<const TopoDS_TShape*> myReplaced;
};

// Whether the healing will project any of the face's edges onto its surface.
inline bool to_project(const TopoDS_Face& face)
{
  TopLoc_Location              location;
  const Handle_<Geom_Surface>& surface = BRep_Tool::Surface(face, location);
  if (surface.IsNull() || !location.IsIdentity() || surface->IsKind(STANDARD_TYPE(Geom_Plane)))
  {
    return false;
  }
  ShapeAnalysis_Edge edges;
  for (TopExp_Explorer e(face, TopAbs_EDGE); e.More(); e.Next())
  {
    const TopoDS_Edge& edge = TopoDS::Edge(e.Current());
    if (!edges.HasPCurve(edge, surface, location))
    {
      return true;
    }
  }
  return false;
}

// The face's projections, worked out on a copy of its wires and edges.
inline void foresee_face(const TopoDS_Face& face, double precision, FaceProjections& into)
{
  try
  {
    // The healing takes a face with a very short edge more finely
    // (ShapeFix_Face::AutoCorrectPrecisionMode). Were this to differ from
    // what it does, the precisions would not match and it would project.
    TopoDS_Shape whole = face;
    const double finer = std::min(precision, ShapeFix::LeastEdgeSize(whole) / 2.0) * 1.00001;
    if (precision > finer && finer > Precision::Confusion())
    {
      precision = finer;
    }
    const TopoDS_Face      bare = TopoDS::Face(face.EmptyCopied());
    BRep_Builder           builder;
    ShapeMap               copies;
    Handle_<ShapeFix_Wire> fixer = new ShapeFix_Wire;
    EdgeFixer::project_with(*fixer->FixEdgeTool(), new Recorder(into));
    fixer->SetPrecision(precision);
    fixer->SetFace(bare);
    // Of what FixEdgeCurves does, only the projections.
    fixer->FixReversed2dMode()       = 0;
    fixer->FixRemovePCurveMode()     = 0;
    fixer->FixAddPCurveMode()        = 1;
    fixer->FixRemoveCurve3dMode()    = 0;
    fixer->FixAddCurve3dMode()       = 0;
    fixer->FixSeamMode()             = 0;
    fixer->FixShiftedMode()          = 0;
    fixer->FixSameParameterMode()    = 0;
    fixer->FixVertexToleranceMode()  = 0;
    for (TopoDS_Iterator w(face, false); w.More(); w.Next())
    {
      if (w.Value().ShapeType() != TopAbs_WIRE)
      {
        continue;
      }
      // Built forward and then turned as the original is: an edge added to a
      // reversed wire is itself reversed.
      TopoDS_Wire wire = TopoDS::Wire(w.Value().EmptyCopied());
      wire.Orientation(TopAbs_FORWARD);
      for (TopoDS_Iterator e(w.Value(), false); e.More(); e.Next())
      {
        const TopoDS_Shape& edge = e.Value();
        TopoDS_Shape        copy;
        const TopoDS_Shape  key = edge.Oriented(TopAbs_FORWARD);
        if (!copies.Find(key, copy))
        {
          copy = key.EmptyCopied();
          for (TopoDS_Iterator v(key, false); v.More(); v.Next())
          {
            builder.Add(copy, v.Value());
          }
          copies.Bind(key, copy);
        }
        builder.Add(wire, copy.Oriented(edge.Orientation()));
      }
      wire.Orientation(w.Value().Orientation());
      fixer->Load(wire);
      if (fixer->NbEdges() == 0)
      {
        continue;
      }
      fixer->FixReorder();
      fixer->FixEdgeCurves();
    }
    const Handle_<Geom_Surface> surface = BRep_Tool::Surface(face);
    into.pointed                        = ShapeAnalysis_Surface(surface).HasSingularities(Precision::Infinite());
  }
  catch (const Standard_Failure&)
  {
    // The healing will meet the same trouble, and deals with it.
    into.asked.clear();
  }
}

// What curves and surfaces work out the first time they are asked and keep,
// worked out now: two threads asking at once could get it half written. Two
// faces share the curve of the edge between them, and two solids any curve
// that the file has both of them on.
inline void settle(Handle_<Geom_Curve> curve)
{
  double step = 0.0;
  while (!curve.IsNull())
  {
    if (const auto spline = Handle_<Geom_BSplineCurve>::DownCast(curve); !spline.IsNull())
    {
      spline->Resolution(1.0, step);
    }
    else if (const auto bezier = Handle_<Geom_BezierCurve>::DownCast(curve); !bezier.IsNull())
    {
      bezier->Resolution(1.0, step);
    }
    const auto trimmed = Handle_<Geom_TrimmedCurve>::DownCast(curve);
    const auto offset  = Handle_<Geom_OffsetCurve>::DownCast(curve);
    curve = !trimmed.IsNull() ? trimmed->BasisCurve() : !offset.IsNull() ? offset->BasisCurve() : Handle_<Geom_Curve>();
  }
}

inline void settle(Handle_<Geom_Surface> surface)
{
  double u = 0.0, v = 0.0;
  while (!surface.IsNull())
  {
    if (const auto spline = Handle_<Geom_BSplineSurface>::DownCast(surface); !spline.IsNull())
    {
      spline->Resolution(1.0, u, v);
    }
    else if (const auto bezier = Handle_<Geom_BezierSurface>::DownCast(surface); !bezier.IsNull())
    {
      bezier->Resolution(1.0, u, v);
    }
    else if (const auto swept = Handle_<Geom_SweptSurface>::DownCast(surface); !swept.IsNull())
    {
      settle(swept->BasisCurve());
    }
    const auto trimmed = Handle_<Geom_RectangularTrimmedSurface>::DownCast(surface);
    const auto offset  = Handle_<Geom_OffsetSurface>::DownCast(surface);
    surface = !trimmed.IsNull() ? trimmed->BasisSurface() : !offset.IsNull() ? offset->BasisSurface() : Handle_<Geom_Surface>();
  }
}

inline void settle(const TopoDS_Face& face, ShapeSet& edges)
{
  settle(BRep_Tool::Surface(face));
  const int known = edges.Extent();
  TopExp::MapShapes(face, TopAbs_EDGE, edges);
  for (int i = known + 1; i <= edges.Extent(); ++i)
  {
    TopLoc_Location location;
    double          first = 0.0, last = 0.0;
    settle(BRep_Tool::Curve(TopoDS::Edge(edges.FindKey(i)), location, first, last));
  }
}

// A shape to heal, and what was foreseen of it.
struct Patient
{
  Handle_<ShapeProcess_ShapeContext> context;
  Foreseen                           foreseen;
};

// Every face's projections, side by side.
inline void foresee(std::vector<Patient>& patients)
{
  struct Work
  {
    TopoDS_Face      face;
    double           precision;
    FaceProjections* into;
  };
  std::vector<Work>                                      work;
  std::vector<std::pair<Foreseen*, const Geom_Surface*>> shared;
  ShapeSet                                               edges;
  for (Patient& patient : patients)
  {
    const double precision = patient.context->RealVal("Tolerance3d", Precision::Confusion());
    ShapeSet     faces;
    TopExp::MapShapes(patient.context->Result(), TopAbs_FACE, faces);
    for (int i = 1; i <= faces.Extent(); ++i)
    {
      const TopoDS_Face& face = TopoDS::Face(faces.FindKey(i));
      settle(face, edges);
      if (!to_project(face))
      {
        continue;
      }
      const Geom_Surface* surface = BRep_Tool::Surface(face).get();
      const auto          place   = patient.foreseen.emplace(surface, FaceProjections());
      if (place.second)
      {
        work.push_back({face, precision, &place.first->second});
      }
      else
      {
        shared.emplace_back(&patient.foreseen, surface);
      }
    }
  }
  crew::share(work.size(), [&](size_t i) { foresee_face(work[i].face, work[i].precision, *work[i].into); }, 16);
  // Two faces on one surface could not be told apart when it is asked for.
  for (const auto& two : shared)
  {
    two.first->erase(two.second);
  }
}

// ShapeFix_Shape set as the reader asks, by the names OpenCASCADE's step
// reads the same settings under.
inline void set_up(ShapeFix_Shape& shape, const Handle_<ShapeProcess_ShapeContext>& context)
{
  const Handle_<ShapeFix_Solid> solid = shape.FixSolidTool();
  const Handle_<ShapeFix_Shell> shell = shape.FixShellTool();
  const Handle_<ShapeFix_Face>  face  = shape.FixFaceTool();
  const Handle_<ShapeFix_Wire>  wire  = shape.FixWireTool();
  shape.SetPrecision(context->RealVal("Tolerance3d", Precision::Confusion()));
  shape.SetMinTolerance(context->RealVal("MinTolerance3d", Precision::Confusion()));
  shape.SetMaxTolerance(context->RealVal("MaxTolerance3d", Precision::Confusion()));
  wire->SetMaxTailAngle(context->RealVal("MaxTailAngle", 0.0) * 3.14159265358979323846 / 180.0);
  wire->SetMaxTailWidth(context->RealVal("MaxTailWidth", -1.0));
  shell->SetNonManifoldFlag(context->IsNonManifold());

  // -1 leaves it to OpenCASCADE whether a fix is needed, 0 never makes it
  // and 1 always does.
  struct Mode
  {
    const char* name;
    int&        mode;
    int         otherwise;
  };
  const Mode modes[] = {
    {"FixFreeShellMode", shape.FixFreeShellMode(), -1},
    {"FixFreeFaceMode", shape.FixFreeFaceMode(), -1},
    {"FixFreeWireMode", shape.FixFreeWireMode(), -1},
    {"FixSameParameterMode", shape.FixSameParameterMode(), -1},
    {"FixSolidMode", shape.FixSolidMode(), -1},
    {"FixVertexPositionMode", shape.FixVertexPositionMode(), 0},
    {"FixVertexToleranceMode", shape.FixVertexTolMode(), -1},
    {"FixShellMode", solid->FixShellMode(), -1},
    {"FixShellOrientationMode", solid->FixShellOrientationMode(), -1},
    {"FixFaceMode", shell->FixFaceMode(), -1},
    {"FixFaceOrientationMode", shell->FixOrientationMode(), -1},
    {"FixWireMode", face->FixWireMode(), -1},
    {"FixOrientationMode", face->FixOrientationMode(), -1},
    {"FixAddNaturalBoundMode", face->FixAddNaturalBoundMode(), -1},
    {"FixMissingSeamMode", face->FixMissingSeamMode(), -1},
    {"FixSmallAreaWireMode", face->FixSmallAreaWireMode(), -1},
    {"RemoveSmallAreaFaceMode", face->RemoveSmallAreaFaceMode(), -1},
    {"FixIntersectingWiresMode", face->FixIntersectingWiresMode(), -1},
    {"FixLoopWiresMode", face->FixLoopWiresMode(), -1},
    {"FixSplitFaceMode", face->FixSplitFaceMode(), -1},
    {"FixReorderMode", wire->FixReorderMode(), -1},
    {"FixSmallMode", wire->FixSmallMode(), -1},
    {"FixConnectedMode", wire->FixConnectedMode(), -1},
    {"FixEdgeCurvesMode", wire->FixEdgeCurvesMode(), -1},
    {"FixDegeneratedMode", wire->FixDegeneratedMode(), -1},
    {"FixLackingMode", wire->FixLackingMode(), -1},
    {"FixSelfIntersectionMode", wire->FixSelfIntersectionMode(), -1},
    {"RemoveLoopMode", wire->ModifyRemoveLoopMode(), -1},
    {"FixReversed2dMode", wire->FixReversed2dMode(), -1},
    {"FixRemovePCurveMode", wire->FixRemovePCurveMode(), -1},
    {"FixRemoveCurve3dMode", wire->FixRemoveCurve3dMode(), -1},
    {"FixAddPCurveMode", wire->FixAddPCurveMode(), -1},
    {"FixAddCurve3dMode", wire->FixAddCurve3dMode(), -1},
    {"FixShiftedMode", wire->FixShiftedMode(), -1},
    {"FixSeamMode", wire->FixSeamMode(), -1},
    {"FixEdgeSameParameterMode", wire->FixSameParameterMode(), -1},
    {"FixNotchedEdgesMode", wire->FixNotchedEdgesMode(), -1},
    {"FixTailMode", wire->FixTailMode(), 0},
    {"FixSelfIntersectingEdgeMode", wire->FixSelfIntersectingEdgeMode(), -1},
    {"FixIntersectingEdgesMode", wire->FixIntersectingEdgesMode(), -1},
    {"FixNonAdjacentIntersectingEdgesMode", wire->FixNonAdjacentIntersectingEdgesMode(), -1},
  };
  for (const Mode& mode : modes)
  {
    mode.mode = context->IntegerVal(mode.name, mode.otherwise);
  }
  solid->CreateOpenSolidMode()  = context->BooleanVal("CreateOpenSolidMode", true);
  wire->ModifyTopologyMode()    = context->BooleanVal("ModifyTopologyMode", false);
  wire->ModifyGeometryMode()    = context->BooleanVal("ModifyGeometryMode", true);
  wire->ClosedWireMode()        = context->BooleanVal("ClosedWireMode", true);
  wire->PreferencePCurveMode()  = context->BooleanVal("PreferencePCurveMode", true);
}

// Heals the shape as OpenCASCADE's "FixShape" does, and leaves in its context
// the healed shape and what became of each part of it.
inline bool heal(Patient& patient, const Message_ProgressRange& progress)
{
  const Handle_<ShapeProcess_ShapeContext>& context = patient.context;
  Handle_<ShapeFix_Shape>                   fixer   = new ShapeFix_Shape;
  set_up(*fixer, context);
  EdgeFixer::project_with(*fixer->FixEdgeTool(), new Player(patient.foreseen));

  Handle_<ShapeExtend_MsgRegistrator> messages;
  if (!context->Messages().IsNull())
  {
    messages = new ShapeExtend_MsgRegistrator;
  }
  fixer->SetMsgRegistrator(messages);
  Handle_<ShapeBuild_ReShape> replacements = new Replacements;
  replacements->ModeConsiderLocation() = true;
  fixer->SetContext(replacements);
  fixer->Init(context->Result());
  Message_ProgressScope scope(progress, nullptr, 1);
  fixer->Perform(scope.Next());
  if (scope.UserBreak())
  {
    return false;
  }
  const TopoDS_Shape healed = fixer->Shape();
  if (healed != context->Result() || (!messages.IsNull() && !messages->MapShape().IsEmpty()))
  {
    context->RecordModification(fixer->Context(), messages);
    context->SetResult(healed);
  }
  return true;
}

// Who takes a shape to be healed later, if anyone does (postponed.hxx).
using Taker = std::function<bool(const Handle_<ShapeProcess_ShapeContext>&)>;

inline Taker& taker()
{
  static Taker one;
  return one;
}

// The step itself, in the place of OpenCASCADE's "FixShape". One that says
// it did nothing leaves the reader with the shape as it was.
inline bool step(const Handle_<ShapeProcess_Context>& any, const Message_ProgressRange& progress)
{
  const Handle_<ShapeProcess_ShapeContext> context = Handle_<ShapeProcess_ShapeContext>::DownCast(any);
  if (context.IsNull() || (taker() && taker()(context)))
  {
    return false;
  }
  std::vector<Patient> one(1);
  one[0].context = context;
  foresee(one);
  return heal(one[0], progress);
}

// Before anything is read: the first step registered under a name is the one
// that is kept. Where OpenCASCADE has its own there already, that one heals.
inline bool install()
{
  return ShapeProcess::RegisterOperator("FixShape", new ShapeProcess_UOperator(step));
}

} // namespace healing

#endif
